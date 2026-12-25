"""Loopback-only HTTP/CONNECT proxy reachable through SLiRP's 10.0.2.2."""
import http.server
import ipaddress
import json
import os
import pathlib
import select
import socket
import struct
import urllib.parse

def public_addresses(host, port, family=socket.AF_UNSPEC):
    """The host's addresses on the public internet, looked up once: callers
    connect to what was checked, not to a name that may answer differently
    the next time. This machine, its network and the cloud's own service
    addresses (169.254.169.254) are not websites."""
    found = []
    for kind, _, _, _, address in socket.getaddrinfo(host, port, family, socket.SOCK_STREAM):
        ip = ipaddress.ip_address(address[0].split('%')[0])
        ip = getattr(ip, 'ipv4_mapped', None) or getattr(ip, 'sixtofour', None) or ip
        if ip.is_global and not ip.is_multicast:
            found.append(address[0])
    if not found:
        raise ValueError('That address is not on the public internet')
    return found

def connect_wifi(host, port):
    if port not in (80, 443):
        raise ValueError('Only website ports 80 and 443 are allowed')
    if os.environ.get('V90_UPLINK', 'wifi') == 'vpngate':
        # The VPN namespace owns the default route and the egress kill switch.
        # Going through the Wi-Fi relay here bypasses that default entirely.
        error = None
        for address in public_addresses(host, port):
            try:
                stream = socket.create_connection((address, port), 15)
            except OSError as caught:
                error = caught
                continue
            stream.settimeout(None)
            return stream
        raise error
    config = json.loads(pathlib.Path('/opt/v90/wifi/wifi-uplink.json').read_text())
    error = None
    for address in public_addresses(host, port, socket.AF_INET):
        stream = socket.create_connection((config['relay_ip'], 9081), 15)
        try:
            stream.settimeout(20)
            stream.sendall(b'V90W' + bytes.fromhex(config['token']) + socket.inet_aton(address) + struct.pack('!H', port))
            if stream.recv(1) != b'\x00':
                raise OSError('Wi-Fi relay could not connect')
            stream.settimeout(None)
            return stream
        except OSError as caught:
            error = caught
            stream.close()
    raise error or OSError('No IPv4 website address')

def bridge(client, remote):
    endpoints = [client, remote]
    while endpoints:
        readable, _, _ = select.select(endpoints, [], [], 90)
        if not readable:
            return
        for source in readable:
            target = remote if source is client else client
            data = source.recv(16384)
            if not data:
                endpoints.remove(source)
                try:
                    target.shutdown(socket.SHUT_WR)
                except OSError:
                    pass
            else:
                target.sendall(data)

class Proxy(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def do_GET(self):
        try:
            target = urllib.parse.urlsplit(self.path)
            if target.scheme != 'http' or not target.hostname or target.username:
                raise ValueError('Expected an absolute HTTP website URL')
            with connect_wifi(target.hostname, target.port or 80) as remote:
                path = urllib.parse.urlunsplit(('', '', target.path or '/', target.query, ''))
                headers = [f'GET {path} HTTP/1.1', f'Host: {target.netloc}', 'Connection: close']
                for name in ('User-Agent', 'Accept', 'Accept-Encoding'):
                    if self.headers.get(name):
                        headers.append(f'{name}: {self.headers[name]}')
                remote.sendall(('\r\n'.join(headers) + '\r\n\r\n').encode('iso-8859-1'))
                bridge(self.connection, remote)
            self.close_connection = True
        except (OSError, ValueError) as error:
            self.send_error(502, str(error))

    def do_CONNECT(self):
        established = False
        try:
            host, port = self.path.rsplit(':', 1)
            if int(port) != 443:
                raise ValueError('HTTPS CONNECT must use port 443')
            with connect_wifi(host, 443) as remote:
                self.send_response(200, 'Connection established')
                self.end_headers()
                established = True
                self.wfile.flush()
                bridge(self.connection, remote)
        except (OSError, ValueError) as error:
            # After 200, these bytes belong to the TLS tunnel. An HTTP 502
            # would corrupt that stream and cannot repair a closed socket.
            if not established:
                self.send_error(502, str(error))
        finally:
            self.close_connection = True

if __name__ == '__main__':
    http.server.ThreadingHTTPServer(('0.0.0.0', 9082), Proxy).serve_forever()
