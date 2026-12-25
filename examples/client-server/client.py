"""Talks to the note server: `client.py add <note>` or `client.py list`."""

import sys
import time
import urllib.request

# A-VM gives every VM of a test the names of the others.
URL = "http://server:8000/notes"
GIVE_UP_SECONDS = 15


def request(note=None):
    # The server may still be starting.
    end = time.monotonic() + GIVE_UP_SECONDS
    while True:
        try:
            with urllib.request.urlopen(URL, data=note, timeout=5) as answer:
                return answer.read().decode()
        except OSError as error:
            if time.monotonic() > end:
                sys.exit(f"no answer from {URL}: {error}")
            time.sleep(0.5)


if sys.argv[1] == "add":
    request(sys.argv[2].encode())
else:
    print(request(), end="")
