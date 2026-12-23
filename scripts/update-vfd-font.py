#!/usr/bin/env python3
"""Draw Barlow in dots, for a Squeezebox's display and for the screens that imitate one.

Writes src/core/vfd-font.bin, which Trill sends to a Boom or Squeezebox 2/3 a column at a time, and the same
letters as two web fonts in branding/fonts/. Needs Pillow, fontTools and Brotli.
"""
from pathlib import Path

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[1]
FONTS = ROOT / "branding/fonts"
HEIGHT, WIDEST = 16, 20
# The web font it becomes, then Barlow's weight and size, the row its letters stand on, how much of a dot
# has to be covered before it's lit, and how wide a space is.
SIZES = [
    ("Trill Display Small", "SemiBold", 11, 10, 95, 3),
    ("Trill Display", "Bold", 17, 13, 110, 4),
]
# English, then every accented letter Barlow has for the languages of Europe, and the punctuation titles use.
CHARACTERS = [*range(32, 127), *range(0xA1, 0x180), *range(0x218, 0x21C), *map(ord, "‘’‚“”„–—…•€™")]


def dots(character: str, source: Path, size: float, base: int, lit: int) -> list[int]:
    """A letter as columns of 16 dots, with the top one in the lowest bit."""
    # An accent on a capital doesn't fit above it, so that letter is drawn smaller until it does.
    while True:
        font = ImageFont.truetype(source, size, layout_engine=ImageFont.Layout.BASIC)
        best = (-1, Image.new("L", (1, 1)))
        # Nudge it along by eighths of a dot, and keep the one that falls most squarely on the dots.
        for nudge in range(8):
            image = Image.new("L", (32, 2 * HEIGHT))
            ImageDraw.Draw(image).text((4 + nudge / 8, HEIGHT + base), character, font=font, fill=255, anchor="ls")
            values = image.tobytes()
            best = max(best, (sum(v if v >= lit else 255 - v for v in values), image), key=lambda b: b[0])
        on = best[1].point(lambda v: 255 * (v >= lit))
        box = on.getbbox()
        if box is None:
            return []
        if box[1] >= HEIGHT:
            break
        size -= 0.5
    assert box[2] - box[0] <= WIDEST, f"{character} is {box[2] - box[0]} dots wide"
    return [sum(1 << y for y in range(HEIGHT) if on.getpixel((x, HEIGHT + y))) for x in range(box[0], box[2])]


def web_font(name: str, glyphs: dict[int, list[int]], base: int) -> None:
    """The same dots as a font, where one dot is a sixteenth of the font size."""
    dot, gap = 64, 11
    names = {code: f"uni{code:04X}" for code in glyphs}
    outlines, widths = {".notdef": TTGlyphPen(None).glyph()}, {".notdef": (3 * dot, 0)}
    for code, columns in glyphs.items():
        pen = TTGlyphPen(None)
        for x, column in enumerate(columns):
            for y in range(HEIGHT):
                if column >> y & 1:
                    left, low = x * dot + gap // 2, (base - 1 - y) * dot + gap // 2
                    right, top = left + dot - gap, low + dot - gap
                    pen.moveTo((left, low))
                    for corner in ((left, top), (right, top), (right, low)):
                        pen.lineTo(corner)
                    pen.closePath()
        outlines[names[code]] = pen.glyph()
        widths[names[code]] = ((len(columns) + 1) * dot, gap // 2)
    font = FontBuilder(16 * dot, isTTF=True)
    font.setupGlyphOrder(list(outlines))
    font.setupCharacterMap(names | {0xA0: names[32]})
    font.setupGlyf(outlines)
    font.setupHorizontalMetrics(widths)
    font.setupHorizontalHeader(ascent=(base + 1) * dot, descent=-4 * dot)
    font.setupNameTable({
        "copyright": "Copyright 2017 The Barlow Project Authors (https://github.com/jpt/barlow)",
        "familyName": name, "styleName": "Regular", "licenseDescription": "SIL Open Font License 1.1",
        "licenseInfoURL": "https://openfontlicense.org",
    })
    font.setupOS2(sTypoAscender=(base + 1) * dot, sTypoDescender=-4 * dot, usWinAscent=(base + 1) * dot, usWinDescent=4 * dot)
    font.setupPost()
    # A fixed date, so that drawing the same letters again gives the same file.
    font.font.recalcTimestamp = False
    font.font["head"].created = font.font["head"].modified = 3_880_000_000
    font.font.flavor = "woff2"
    font.save(FONTS / f"{name.lower().replace(' ', '-')}.woff2")


def main() -> None:
    drawn = TTFont(FONTS / "BarlowSemiCondensed-Bold.ttf").getBestCmap()
    characters = sorted(code for code in CHARACTERS if code in drawn)
    display = bytearray()
    for name, weight, size, base, lit, space in SIZES:
        source = FONTS / f"BarlowSemiCondensed-{weight}.ttf"
        glyphs = {code: dots(chr(code), source, size, base, lit) or [0] * space for code in characters}
        web_font(name, glyphs, base)
        for columns in glyphs.values():
            display.append(len(columns))
            for column in columns + [0] * (WIDEST - len(columns)):
                display += column.to_bytes(2, "little")
    # How many characters there are and which they are, in order, so that a letter can be looked up.
    index = b"".join(number.to_bytes(2, "little") for number in [len(characters), *characters])
    (ROOT / "src/core/vfd-font.bin").write_bytes(index + display)


if __name__ == "__main__":
    main()
