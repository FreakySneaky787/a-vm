"""A note server: POST /notes adds a note, GET /notes returns them all.

It keeps the notes in the file it is started with.
"""

import http.server
import os
import pathlib
import sys

NOTES = pathlib.Path(sys.argv[1])


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        notes = NOTES.read_bytes() if NOTES.exists() else b""
        self.send_response(200)
        self.send_header("Content-Length", str(len(notes)))
        self.end_headers()
        self.wfile.write(notes)

    def do_POST(self):
        note = self.rfile.read(int(self.headers["Content-Length"]))
        with NOTES.open("ab") as file:
            file.write(note + b"\n")
            # A note that was accepted survives a power failure.
            file.flush()
            os.fsync(file.fileno())
        self.send_response(204)
        self.end_headers()


http.server.ThreadingHTTPServer(("", 8000), Handler).serve_forever()
