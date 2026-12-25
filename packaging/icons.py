#!/usr/bin/env python3
"""Writes assets/icon.svg in the format each system wants.

Run from the repository root after changing the icon: python3 packaging/icons.py
Needs a renderer: pip install resvg-py
"""

import re
import struct
import zlib

import resvg_py

SVG = open("assets/icon.svg", encoding="utf-8").read()
SIDE = 360  # Of the drawing, see its viewBox.


def render(svg, size):
    return bytes(resvg_py.svg_to_bytes(svg_string=svg, width=size, height=size))


def icon(size):
    return render(SVG, size)


def with_margin(size):
    """macOS icons keep some room around the square."""
    room = SIDE * 0.125
    box = f"{-room} {-room} {SIDE + 2 * room} {SIDE + 2 * room}"
    return render(SVG.replace(f'viewBox="0 0 {SIDE} {SIDE}"', f'viewBox="{box}"'), size)


def filled(size):
    """iPhones round the corners themselves, and don't take transparent icons."""
    return without_alpha(render(re.sub(r' rx="\d+"', "", SVG, count=1), size))


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def without_alpha(png):
    """The same picture, for one that is opaque everywhere."""
    chunks, at = {}, 8
    while at < len(png):
        length, kind = struct.unpack(">I4s", png[at : at + 8])
        chunks[kind] = chunks.get(kind, b"") + png[at + 8 : at + 8 + length]
        at += length + 12
    width, height, depth, color, *_, interlaced = struct.unpack(">IIBBBBB", chunks[b"IHDR"])
    assert (depth, color, interlaced) == (8, 6, 0), "not what resvg writes"
    data, stride = zlib.decompress(chunks[b"IDAT"]), 4 * width
    above, rows = bytes(stride), []
    for y in range(height):
        start = y * (stride + 1)
        method, row = data[start], bytearray(data[start + 1 : start + 1 + stride])
        for x in range(stride):
            left, up = row[x - 4] if x >= 4 else 0, above[x]
            corner = above[x - 4] if x >= 4 else 0
            guess = left + up - corner
            paeth = min((left, up, corner), key=lambda value: abs(guess - value))
            row[x] = (row[x] + (0, left, up, (left + up) // 2, paeth)[method]) & 255
        assert row[3::4] == b"\xff" * width, "the icon has holes"
        above = bytes(row)
        del row[3::4]
        rows.append(b"\0" + bytes(row))
    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    pixels = zlib.compress(b"".join(rows), 9)
    return png[:8] + chunk(b"IHDR", header) + chunk(b"IDAT", pixels) + chunk(b"IEND", b"")


def write(path, data):
    with open(path, "wb") as file:
        file.write(data)
    print(f"{path}: {len(data)} bytes")


for size in (32, 64, 256):
    write(f"assets/icon-{size}.png", icon(size))

images = [(size, icon(size)) for size in (16, 20, 24, 32, 48, 64, 256)]
offset = 6 + 16 * len(images)
ico = struct.pack("<HHH", 0, 1, len(images))
for size, data in images:
    ico += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
write("assets/icon.ico", ico + b"".join(data for _, data in images))

entries = b""
for kind, size in [(b"ic11", 32), (b"ic12", 64), (b"ic07", 128), (b"ic08", 256), (b"ic09", 512), (b"ic10", 1024)]:
    data = with_margin(size)
    entries += kind + struct.pack(">I", len(data) + 8) + data
write("assets/icon.icns", b"icns" + struct.pack(">I", len(entries) + 8) + entries)

write("ios/App/Assets.xcassets/AppIcon.appiconset/icon.png", filled(1024))
