"""Loopback-only NUT fixture for integration.ps1."""

import socketserver
import time
from pathlib import Path


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        if self.rfile.readline() != b"LIST VAR test\n":
            return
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
            flags = mode.replace("_", " ")
            self.wfile.write(f'VAR test ups.status "{flags}"\n'.encode())
            self.wfile.write(b'VAR test battery.charge "20"\n')
        self.wfile.write(b"END LIST VAR test\n")


with socketserver.ThreadingTCPServer(("127.0.0.1", 0), Handler) as server:
    Path("port.tmp").write_text(str(server.server_address[1]))
    Path("port.tmp").replace("port")
    server.serve_forever()
