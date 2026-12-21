#!/usr/bin/env python3
"""Draws the app icon and writes it in the format each system wants.

Run from the repository root after changing the design: python3 packaging/icons.py
Needs nothing but Python.
"""

import math
import struct
import zlib

RED, WHITE = (220, 38, 38), (255, 255, 255)


def coverage(distance, pixel):
    """How much of a pixel a shape covers, given the distance to its edge."""
    return min(1.0, max(0.0, 0.5 - distance / pixel))


def draw(size, margin, transparent=True):
    """A white Q on a red rounded square, or one that fills the whole image if
    that can't be transparent. Shapes are in a 0..1 space."""
    pixel = 1 / size
    half, radius = 0.5 - margin, (1 - 2 * margin) * 0.22
    scale = 1 - 2 * margin
    rows = []
    for row in range(size):
        line = bytearray([0])
        y = (row + 0.5) * pixel - 0.5
        for column in range(size):
            x = (column + 0.5) * pixel - 0.5
            dx, dy = abs(x) - half + radius, abs(y) - half + radius
            square = math.hypot(max(dx, 0), max(dy, 0)) + min(max(dx, dy), 0) - radius
            # The ring of the Q, then its tail as a thick line.
            u, v = x / scale, y / scale + 0.02
            ring = abs(math.hypot(u, v) - 0.2) - 0.045
            along = min(1.0, max(0.0, ((u - 0.08) + (v - 0.08)) / 0.28))
            tail = math.hypot(u - 0.08 - 0.14 * along, v - 0.08 - 0.14 * along) - 0.042
            ink = coverage(min(ring, tail) * scale, pixel)
            line += bytes(round(a + (b - a) * ink) for a, b in zip(RED, WHITE))
            if transparent:
                line.append(round(255 * coverage(square, pixel)))
        rows.append(bytes(line))
    return png(size, b"".join(rows), transparent)


def png(size, raw, transparent):
    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    header = struct.pack(">IIBBBBB", size, size, 8, 6 if transparent else 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def write(path, data):
    with open(path, "wb") as file:
        file.write(data)
    print(f"{path}: {len(data)} bytes")


write("assets/icon-64.png", draw(64, 0))
write("assets/icon-256.png", draw(256, 0))

images = [(size, draw(size, 0)) for size in (16, 32, 48, 256)]
offset = 6 + 16 * len(images)
ico = struct.pack("<HHH", 0, 1, len(images))
for size, data in images:
    ico += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
write("assets/icon.ico", ico + b"".join(data for _, data in images))

# macOS icons keep some room around the square.
kinds = [(b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512)]
entries = b""
for kind, size in kinds:
    data = draw(size, 0.1)
    entries += kind + struct.pack(">I", len(data) + 8) + data
write("assets/icon.icns", b"icns" + struct.pack(">I", len(entries) + 8) + entries)

# iPhones round the corners themselves.
write("ios/App/Assets.xcassets/AppIcon.appiconset/icon.png", draw(1024, 0, transparent=False))
