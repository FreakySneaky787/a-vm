#!/usr/bin/env python3
"""Generate the A-VM logo: the SVG source, the PNG sizes and the Windows icon.

The geometry below is the single source of truth. The SVG is written from it, and the
PNGs and the .ico are rasterized from it with the standard library only (no image
package, no SVG renderer), so the files can be rebuilt on any host.

    python3 -I scripts/make-logo.py           write the files
    python3 -I scripts/make-logo.py --check   fail if a committed file differs

The design is in docs/DESIGN_SYSTEM.md, "Logo".
"""

import math
import struct
import sys
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Colors come from the design system's dark theme (`bg`, `accent`, `text`).
TILE = (0x17, 0x18, 0x1C)
ACCENT = (0x3B, 0x86, 0xE0)
CURSOR = (0xE6, 0xE8, 0xEB)

# Geometry in a 128 x 128 box.
SIZE = 128
TILE_RADIUS = 28
LEGS = [(29.5, 98.5), (64.0, 29.5), (98.5, 98.5)]
LEG_WIDTH = 13.5
CURSOR_BOX = (52.0, 73.0, 76.0, 86.5)  # left, top, right, bottom

# Outputs: path (relative to the repository root) -> pixel size.
PNGS = {
    "crates/avm-desktop/icons/32x32.png": 32,
    "crates/avm-desktop/icons/128x128.png": 128,
    "crates/avm-desktop/icons/icon.png": 256,
    "assets/logo/a-vm-512.png": 512,
}
ICO = "crates/avm-desktop/icons/icon.ico"
ICO_SIZES = [16, 24, 32, 48, 64, 256]
SVG = "assets/logo/a-vm.svg"


def hex_color(rgb):
    return "#%02x%02x%02x" % rgb


def svg_text():
    points = " ".join("%g,%g" % p for p in LEGS)
    left, top, right, bottom = CURSOR_BOX
    return (
        '<svg xmlns="http://www.w3.org/2000/svg" width="128" height="128" viewBox="0 0 128 128" '
        'role="img">\n'
        "  <title>A-VM</title>\n"
        '  <rect width="128" height="128" rx="%d" fill="%s"/>\n'
        '  <polyline points="%s" fill="none" stroke="%s" stroke-width="%g" '
        'stroke-linecap="round" stroke-linejoin="round"/>\n'
        '  <rect x="%g" y="%g" width="%g" height="%g" fill="%s"/>\n'
        "</svg>\n"
        % (
            TILE_RADIUS,
            hex_color(TILE),
            points,
            hex_color(ACCENT),
            LEG_WIDTH,
            left,
            top,
            right - left,
            bottom - top,
            hex_color(CURSOR),
        )
    )


def segment_distance_squared(px, py, a, b):
    ax, ay = a
    bx, by = b
    dx, dy = bx - ax, by - ay
    t = ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)
    t = max(0.0, min(1.0, t))
    cx, cy = ax + t * dx, ay + t * dy
    return (px - cx) ** 2 + (py - cy) ** 2


def sample(x, y):
    """The color at a point of the 128 box, or None outside the tile."""
    inner = SIZE / 2 - TILE_RADIUS
    dx = max(abs(x - SIZE / 2) - inner, 0.0)
    dy = max(abs(y - SIZE / 2) - inner, 0.0)
    if dx * dx + dy * dy > TILE_RADIUS * TILE_RADIUS:
        return None
    left, top, right, bottom = CURSOR_BOX
    if left <= x <= right and top <= y <= bottom:
        return CURSOR
    half = LEG_WIDTH / 2
    for a, b in zip(LEGS, LEGS[1:]):
        if segment_distance_squared(x, y, a, b) <= half * half:
            return ACCENT
    return TILE


def render(size):
    """Raw RGBA rows, anti-aliased by supersampling."""
    grid = 8 if size <= 64 else 4 if size <= 256 else 3
    scale = SIZE / size
    rows = []
    for py in range(size):
        row = bytearray()
        for px in range(size):
            covered = 0
            red = green = blue = 0
            for j in range(grid):
                y = (py + (j + 0.5) / grid) * scale
                for i in range(grid):
                    color = sample((px + (i + 0.5) / grid) * scale, y)
                    if color is not None:
                        covered += 1
                        red += color[0]
                        green += color[1]
                        blue += color[2]
            if covered == 0:
                row += b"\x00\x00\x00\x00"
            else:
                alpha = round(255 * covered / (grid * grid))
                row += bytes((round(red / covered), round(green / covered), round(blue / covered), alpha))
        rows.append(bytes(row))
    return rows


def png_bytes(size):
    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    raw = b"".join(b"\x00" + row for row in render(size))
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def ico_bytes(pngs):
    header = struct.pack("<HHH", 0, 1, len(pngs))
    offset = 6 + 16 * len(pngs)
    entries = b""
    data = b""
    for size, png in pngs:
        entries += struct.pack(
            "<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(png), offset + len(data)
        )
        data += png
    return header + entries + data


def outputs():
    cache = {}

    def png(size):
        if size not in cache:
            cache[size] = png_bytes(size)
        return cache[size]

    files = {SVG: svg_text().encode()}
    for path, size in PNGS.items():
        files[path] = png(size)
    files[ICO] = ico_bytes([(size, png(size)) for size in ICO_SIZES])
    return files


def main():
    check = "--check" in sys.argv[1:]
    stale = []
    for path, data in outputs().items():
        target = ROOT / path
        if check:
            # Git may check text files out with CRLF on Windows.
            current = target.read_bytes() if target.exists() else None
            if path.endswith(".svg") and current is not None:
                current = current.replace(b"\r\n", b"\n")
            if current != data:
                stale.append(path)
        else:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
            print("wrote %s (%d bytes)" % (path, len(data)))
    if stale:
        print("out of date, run scripts/make-logo.py: " + ", ".join(stale))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
