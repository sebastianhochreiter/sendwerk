#!/usr/bin/env python3
"""Generate the Sendwerk add-in icons as plain RGBA PNGs (stdlib only).

The Office add-in manifest does not accept SVG icons, so the brand mark is
drawn here pixel by pixel (rounded square in Sendwerk blue, white up-arrow)
and written with zlib/struct. 4x4 supersampling smooths the edges.

Usage: python3 scripts/make-icons.py   (writes assets/icon-{16,32,64,80}.png)
"""
from __future__ import annotations

import struct
import zlib
from pathlib import Path

BG = (0x1F, 0x5E, 0xFF)  # --accent from the Sendwerk web UI
FG = (0xFF, 0xFF, 0xFF)
SIZES = (16, 32, 64, 80)


def inside_rounded_square(x: float, y: float, margin: float, radius: float) -> bool:
    lo, hi = margin, 1.0 - margin
    if x < lo or x > hi or y < lo or y > hi:
        return False
    cx = min(max(x, lo + radius), hi - radius)
    cy = min(max(y, lo + radius), hi - radius)
    return (x - cx) ** 2 + (y - cy) ** 2 <= radius * radius


def inside_arrow(x: float, y: float) -> bool:
    # Shaft.
    if 0.425 <= x <= 0.575 and 0.46 <= y <= 0.78:
        return True
    # Head: triangle with apex at the top, base at y = 0.52.
    if 0.24 <= x <= 0.76 and 0.22 <= y <= 0.52:
        left = (x - 0.5) / (0.5 - 0.24)  # -1 at the left corner
        return abs(left) <= (y - 0.22) / (0.52 - 0.22)
    return False


def render(size: int) -> bytes:
    ss = 4
    rows = []
    for py in range(size):
        row = bytearray()
        for px in range(size):
            bg_hit = fg_hit = 0
            for sy in range(ss):
                for sx in range(ss):
                    x = (px + (sx + 0.5) / ss) / size
                    y = (py + (sy + 0.5) / ss) / size
                    if inside_rounded_square(x, y, 0.04, 0.2):
                        bg_hit += 1
                        if inside_arrow(x, y):
                            fg_hit += 1
            total = ss * ss
            if bg_hit == 0:
                row += b"\x00\x00\x00\x00"
                continue
            alpha = round(255 * bg_hit / total)
            if fg_hit:
                # Blend the white arrow over the blue square.
                mix = fg_hit / bg_hit
                rgb = tuple(round(BG[i] * (1 - mix) + FG[i] * mix) for i in range(3))
            else:
                rgb = BG
            row += bytes((rgb[0], rgb[1], rgb[2], alpha))
        rows.append(row)
    return b"".join(rows)


def png_bytes(size: int, pixels: bytes) -> bytes:
    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    raw = b"".join(b"\x00" + pixels[y * size * 4:(y + 1) * size * 4] for y in range(size))
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)  # 8-bit RGBA, no interlace
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", ihdr)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def main() -> None:
    out = Path(__file__).resolve().parent.parent / "assets"
    out.mkdir(parents=True, exist_ok=True)
    for size in SIZES:
        target = out / f"icon-{size}.png"
        target.write_bytes(png_bytes(size, render(size)))
        print(f"wrote {target} ({target.stat().st_size} bytes, {size}x{size})")


if __name__ == "__main__":
    main()
