#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Validates A-VM junit.xml reports against the pinned JUnit schema.

Usage: python scripts/check-junit.py <junit.xml>...
Needs the `xmlschema` package (pip install xmlschema). Exit 0 when every
file is valid, 1 otherwise.
"""

import hashlib
import pathlib
import sys

XSD = (pathlib.Path(__file__).resolve().parent.parent
       / "crates" / "avm-test-engine" / "tests" / "fixtures" / "junit-10.xsd")
XSD_SHA256 = "a1a816f58d1bf95ebabf371994df0b9246dee66ea9572fbec4f9296f1b2c0ff6"


def main(paths):
    if not paths:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    import xmlschema

    # Normalize line endings: a checkout may have CRLF.
    data = XSD.read_bytes().replace(b"\r\n", b"\n")
    digest = hashlib.sha256(data).hexdigest()
    if digest != XSD_SHA256:
        print(f"{XSD}: unexpected SHA-256 {digest}", file=sys.stderr)
        return 2
    schema = xmlschema.XMLSchema(data.decode("utf-8"))
    ok = True
    for path in paths:
        errors = list(schema.iter_errors(path))
        if errors:
            ok = False
            for e in errors:
                print(f"{path}: {e.reason} at {e.path}", file=sys.stderr)
        else:
            print(f"{path}: valid")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
