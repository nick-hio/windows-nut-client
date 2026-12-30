"""Loopback-only NUT fixture for integration.ps1 and update.ps1."""

import socketserver
import sys
import time
from pathlib import Path


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        command = self.rfile.readline()
        if command == b'USERNAME "monitor"\n':
            self.wfile.write(b"OK\n")
            if self.rfile.readline() != b'PASSWORD "fixture"\n':
                self.wfile.write(b"ERR ACCESS-DENIED\n")
                return
            self.wfile.write(b"OK\n")
            command = self.rfile.readline()
            if command == b"LOGIN test\n":
                if self.server.reject_login:
                    self.server.reject_login = False
                    self.wfile.write(b"ERR ACCESS-DENIED\n")
                    return
                self.wfile.write(b"OK\n")
                while self.rfile.readline() == b"GET NUMLOGINS test\n":
                    self.wfile.write(b"NUMLOGINS test 1\n")
                return
        if command == b"LIST UPS\n":
            self.wfile.write(b'BEGIN LIST UPS\nUPS test "Office UPS"\nUPS rack "Server rack"\nEND LIST UPS\n')
            return
        if command == b"VER\n":
            self.wfile.write(b"Network UPS Tools upsd 2.8.2\n")
            if self.rfile.readline() == b"NETVER\n":
                self.wfile.write(b"1.3\n")
            return
        if command == b"LIST VAR rack\n":
            self.wfile.write(b'BEGIN LIST VAR rack\nVAR rack ups.status "FSD"\n'
                             b'VAR rack ups.serial "rack-42"\nVAR rack battery.charge "7"\n'
                             b'VAR rack battery.runtime "110"\nVAR rack ups.load "30"\nEND LIST VAR rack\n')
            return
        if command == b"GET DESC rack ups.serial\n":
            self.wfile.write(b'DESC rack ups.serial "Rack serial number"\n')
            return
        if command != b"LIST VAR test\n":
            return
        if self.server.update:
            # Never report an outage during a live handoff.
            mode = "stale" if self.server.reject_read else "OL"
            self.server.reject_read = False
        else:
            mode = Path("mode").read_text().strip()
        if mode == "stale":
            self.wfile.write(b"ERR DATA-STALE\n")
            return
        self.wfile.write(b"BEGIN LIST VAR test\n")
        if mode == "stall":
            time.sleep(10)  # Longer than the client's five-second timeout.
            return
        if mode == "malformed":
            self.wfile.write(b'VAR test ups.status "OB LB"\ninvalid\n')
        elif mode == "duplicate":
            self.wfile.write(b'VAR test ups.status "OB"\nVAR test battery.charge "90"\nVAR test battery.charge "20"\n')
        else:
            self.wfile.write(b'VAR test ups.serial "private-serial"\nVAR test input.voltage "121.4"\n')
            flags = mode.replace("_", " ")
            self.wfile.write(f'VAR test ups.status "{flags}"\n'.encode())
            self.wfile.write(b'VAR test battery.charge "20"\n')
        self.wfile.write(b"END LIST VAR test\n")


with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler) as server:
    server.update = server.reject_login = server.reject_read = sys.argv[1:] == ["--update"]
    print(server.server_address[1], flush=True)
    server.serve_forever()
