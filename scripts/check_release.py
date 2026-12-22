# SPDX-License-Identifier: Apache-2.0
"""Checks that no file of a release archive names the machine that built it.

rustc writes the source paths of panics into the programs, and those start
with the builder's home directory. scripts/package-release.sh and .ps1 map
them to neutral ones and run this on the staged files:

    python3 -I scripts/check_release.py <directory> [<build directory> ...]

No file may contain the home directory, the repository's directory or one of
the build directories.
"""

import sys
from pathlib import Path


def spellings(path):
    """`path` in lower case, as the bytes a file may hold it in."""
    forms = {path, path.replace("\\", "/"), path.replace("\\", "\\\\")}
    return {f.lower().encode(e) for f in forms for e in ("utf-8", "utf-16-le")}


def main():
    if len(sys.argv) < 2 or not Path(sys.argv[1]).is_dir():
        sys.exit(__doc__)
    root = Path(sys.argv[1])
    repo = Path(__file__).resolve().parent.parent
    forms = set()
    for path in (Path.home(), repo, *map(Path, sys.argv[2:])):
        forms |= spellings(str(path)) | spellings(str(path.resolve()))
    files = sorted(p for p in root.rglob("*") if p.is_file())
    if not files:
        sys.exit(f"no files in {root}")
    found = False
    for file in files:
        data = file.read_bytes().lower()
        if any(form in data for form in forms):
            print(f"{file.relative_to(root)} names a directory of this machine", file=sys.stderr)
            found = True
    if found:
        sys.exit(1)
    print(f"{root.name}: {len(files)} files, no directory of this machine in them")


if __name__ == "__main__":
    main()
