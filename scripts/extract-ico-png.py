#!/usr/bin/env python3
"""Writes the largest PNG-compressed entry of an .ico to a .png: extract-ico-png.py in.ico out.png"""
import struct, sys

d = open(sys.argv[1], "rb").read()
n = struct.unpack("<H", d[4:6])[0]
best = max(
    (struct.unpack("<II", d[14 + 16 * i : 22 + 16 * i]) + (i,) for i in range(n)),
    key=lambda e: e[0] if d[e[1] : e[1] + 4] == b"\x89PNG" else 0,
)
size, off, _ = best
open(sys.argv[2], "wb").write(d[off : off + size])
