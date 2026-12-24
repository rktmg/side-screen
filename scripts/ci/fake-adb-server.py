#!/usr/bin/env python3
"""An adb server that knows one phone, which is connected over Wi-Fi and still
has a tunnel for SideScreen. Prints every request. Usage: <port>"""
import socket
import sys
import threading

DEVICES = "192.168.1.23:5555      device product:x model:Wifi_Phone device:d transport_id:1\n"
tunnel = ["UsbFfs tcp:54321 tcp:54321\n"]


def text(s):
    return b"%04x" % len(s) + s.encode()


def serve(s):
    while True:
        head = s.recv(4, socket.MSG_WAITALL)
        if len(head) < 4:
            return
        service = s.recv(int(head, 16), socket.MSG_WAITALL).decode()
        print(service, flush=True)
        if service.startswith("host:transport:"):
            s.sendall(b"OKAY")
            continue
        if service == "host:track-devices":
            s.sendall(b"OKAY" + text("192.168.1.23:5555\tdevice\n"))
            s.recv(1)  # until the app leaves
        elif service == "host:devices-l":
            s.sendall(b"OKAY" + text(DEVICES))
        elif service == "reverse:list-forward":
            s.sendall(b"OKAY" + text("".join(tunnel)))
        elif service.startswith("reverse:"):
            if "killforward" in service:
                tunnel.clear()
            s.sendall(b"OKAYOKAY")
        s.close()
        return


server = socket.create_server(("127.0.0.1", int(sys.argv[1])))
while True:
    threading.Thread(target=serve, args=(server.accept()[0],), daemon=True).start()
