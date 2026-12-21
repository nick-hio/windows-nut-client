"""Loopback-only NUT fixture for integration.ps1, inside the test container."""

import socketserver
import time
from pathlib import Path


class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        if self.rfile.readline() != b"LIST VAR test\n":
            return
        mode = Path("/tmp/mode").read_text().strip()
        self.wfile.write(b"BEGIN LIST VAR test\n")
        if mode == "stall":
            time.sleep(10)  # Longer than the client's five-second timeout.
            return
        if mode == "malformed":
            self.wfile.write(b'VAR test ups.status "OB LB"\ninvalid\n')
        else:
            flags = mode.replace("_", " ")
            self.wfile.write(f'VAR test ups.status "{flags}"\n'.encode())
            self.wfile.write(b'VAR test battery.charge "20"\n')
        self.wfile.write(b"END LIST VAR test\n")


with socketserver.ThreadingTCPServer(("127.0.0.1", 3493), Handler) as server:
    server.serve_forever()
