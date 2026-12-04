#!/usr/bin/env python3
"""Rasterize Trill's Nunito font for the two-line Squeezebox VFD."""
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

root = Path(__file__).resolve().parents[1]
source = root / "branding/fonts/Nunito.ttf"
target = root / "src/core/vfd-font.bin"
glyphs = bytearray()
for size in (11, 16):
    font = ImageFont.truetype(source, size)
    font.set_variation_by_axes([700])
    for code in range(32, 127):
        glyph = chr(code)
        box = font.getbbox(glyph)
        width = max(round(font.getlength(glyph)), box[2])
        assert width <= 20
        pixels = Image.new("L", (20, 16))
        ImageDraw.Draw(pixels).text((0, -3), glyph, font=font, fill=255)
        glyphs.append(width)
        for x in range(20):
            column = sum((1 << y) for y in range(16) if pixels.getpixel((x, y)) >= 104)
            glyphs.extend(column.to_bytes(2, "little"))
target.write_bytes(glyphs)
