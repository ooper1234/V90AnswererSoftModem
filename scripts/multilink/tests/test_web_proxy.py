import importlib.util
import pathlib
import socket

import pytest

spec = importlib.util.spec_from_file_location('web_proxy', pathlib.Path(__file__).parents[1] / 'web_proxy.py')
web_proxy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(web_proxy)


@pytest.mark.parametrize('host', ['169.254.169.254', '127.0.0.1', '10.0.2.2', '192.168.1.1', '172.17.0.1',
                                  '100.64.0.1', '0.0.0.0', '::1', '::ffff:127.0.0.1', 'fd00::1', 'localhost'])
@pytest.mark.parametrize('uplink', ['wifi', 'vpngate'])
def test_only_the_public_internet_is_reachable(monkeypatch, tmp_path, host, uplink):
    def connected(*_):
        raise AssertionError('connected')
    monkeypatch.setenv('V90_UPLINK', uplink)
    monkeypatch.setattr(web_proxy.pathlib.Path, 'read_text', lambda _: '{"relay_ip": "192.0.2.1", "token": ""}')
    monkeypatch.setattr(web_proxy.socket, 'create_connection', connected)
    with pytest.raises((ValueError, OSError)):
        web_proxy.connect_wifi(host, 80)


def test_the_address_that_was_checked_is_the_one_connected_to(monkeypatch):
    seen = []
    class Stream:
        def settimeout(self, _): pass
    monkeypatch.setenv('V90_UPLINK', 'vpngate')
    monkeypatch.setattr(web_proxy.socket, 'getaddrinfo', lambda *_: [
        (socket.AF_INET, socket.SOCK_STREAM, 6, '', ('127.0.0.1', 80)),
        (socket.AF_INET, socket.SOCK_STREAM, 6, '', ('1.1.1.1', 80))])
    monkeypatch.setattr(web_proxy.socket, 'create_connection', lambda to, _: seen.append(to) or Stream())
    web_proxy.connect_wifi('example.test', 80)
    assert seen == [('1.1.1.1', 80)]
