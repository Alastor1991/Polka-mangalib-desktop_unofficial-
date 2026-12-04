"""Рисует одну точку растра на прозрачной плитке 8×8."""

import struct
import zlib
from pathlib import Path


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def tile():
    pixels = bytearray()
    for y in range(8):
        pixels.append(0)  # Строка PNG без фильтра.
        for x in range(8):
            inside = sum(
                (x + (i + 0.5) / 16 - 4) ** 2 + (y + (j + 0.5) / 16 - 4) ** 2 <= 2.6**2
                for i in range(16)
                for j in range(16)
            )
            pixels.extend((255, 255, 255, round(255 * inside / 256)))
    header = struct.pack(">IIBBBBB", 8, 8, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b"")


if __name__ == "__main__":
    path = Path(__file__).resolve().parents[2] / "crates/polka/ui/textures/halftone.png"
    path.write_bytes(tile())
