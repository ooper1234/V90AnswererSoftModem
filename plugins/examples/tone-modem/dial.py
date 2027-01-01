#!/usr/bin/env python3
"""Calls the server with the tone modem, without a telephone: straight into the
modem's sound port, on the server itself. What you type goes to the server.

  python3 dial.py [PORT]      the PACER_PORT or ANSWERER_PORT of stack.env
"""
import select
import socket
import struct
import sys
import time

from plugin import CALLER, SERVER, Receiver, Sender


def main(port):
    s = socket.create_connection(("127.0.0.1", port))
    s.sendall(struct.pack("!BH", 1, 16) + bytes(15) + b"\x90")
    receiver, sender, typed = Receiver(SERVER), Sender(CALLER), bytearray()
    due, buffer, connected = time.monotonic(), b"", False
    while True:
        due += 0.02
        sound = sender.samples(160, lambda: typed.pop(0) if typed and connected else None)
        s.sendall(struct.pack("!BH", 0x10, 320) + sound.tobytes())
        while (left := due - time.monotonic()) > 0:
            for ready in select.select([s, sys.stdin] if connected else [s], [], [], left)[0]:
                if ready is sys.stdin:
                    text = sys.stdin.readline()
                    if not text:
                        return
                    typed += text.replace("\n", "\r").encode()
                    continue
                data = s.recv(65536)
                if not data:
                    print("\nNO CARRIER")
                    return
                buffer += data
                while len(buffer) >= 3 and len(buffer) >= 3 + int.from_bytes(buffer[1:3], "big"):
                    size = int.from_bytes(buffer[1:3], "big")
                    message, buffer = buffer[:3 + size], buffer[3 + size:]
                    if message[0] == 0x10:
                        for (x,) in struct.iter_unpack("<h", message[3:]):
                            byte = receiver.sample(x)
                            if byte is not None and connected:
                                sys.stdout.write(chr(byte))
                                sys.stdout.flush()
                        if not connected and receiver.held > 4000:
                            connected = True
                            print("CONNECT 300", flush=True)


main(int(sys.argv[1]) if len(sys.argv) > 1 else 9093)
