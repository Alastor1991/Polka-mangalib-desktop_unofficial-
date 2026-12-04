"""Рисует плитки растра: одна точка на прозрачной плитке.

halftone.png (8×8, точка радиусом 2,6) идёт на крупный растр, halftone-fine.png
(6×6, точка радиусом 1,5) на растровые тени: в полосу тени шириной 8 px
помещается полторы строки точек, и она читается как скринтон, а не как пунктир
или муар.
"""

import struct
import zlib
from pathlib import Path


def chunk(kind, data):
    return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))


def tile(size, radius):
    half = size / 2
    pixels = bytearray()
    for y in range(size):
        pixels.append(0)  # Строка PNG без фильтра.
        for x in range(size):
            inside = sum(
                (x + (i + 0.5) / 16 - half) ** 2 + (y + (j + 0.5) / 16 - half) ** 2 <= radius**2
                for i in range(16)
                for j in range(16)
            )
            pixels.extend((255, 255, 255, round(255 * inside / 256)))
    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(pixels)) + chunk(b"IEND", b"")


if __name__ == "__main__":
    out = Path(__file__).resolve().parents[2] / "crates/polka/ui/textures"
    (out / "halftone.png").write_bytes(tile(8, 2.6))
    (out / "halftone-fine.png").write_bytes(tile(6, 1.5))
