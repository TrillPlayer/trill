#!/usr/bin/env python3
"""Build Trill's logo lockups and PNG exports from the SVG masters in svg/.

Masters (edit these, then run this script):
  svg/trill-icon.svg        round app icon
  svg/trill-bird-light.svg  bird for light backgrounds (navy)
  svg/trill-bird-dark.svg   bird for dark backgrounds (gold)
  svg/trill-wordmark.svg    "trill" in Nunito Black, as paths

Writes svg/trill-nothing-playing.svg (the pale wren on navy) too.

Writes svg/trill-logo-{horizontal,stacked}-{light,dark}.svg and the PNGs in
light/ and dark/, plus Preview.png. Needs Inkscape on the PATH.
"""

import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent
SVG = ROOT / "svg"
SIZES = [32, 64, 128, 192, 256, 512, 1024]
THEMES = {
    # wordmark colour, background colour
    "light": ("#0d3654", "#f8f5ef"),
    "dark": ("#fcf0df", "#101d2a"),
}


def inner(svg: str) -> tuple[str, list[float]]:
    """An SVG's viewBox numbers and its content without the outer element."""
    box = [float(v) for v in re.search(r'viewBox="([^"]+)"', svg).group(1).split()]
    body = re.sub(r"^<svg[^>]*>", "", svg.strip())
    return re.sub(r"</svg>$", "", body), box


def nested(svg: str, x: float, y: float, height: float) -> tuple[str, float]:
    """Place a whole SVG at (x, y) scaled to `height`; returns it and its width."""
    body, (bx, by, bw, bh) = inner(svg)
    width = bw * height / bh
    return (f'<svg x="{x:.2f}" y="{y:.2f}" width="{width:.2f}" height="{height:.2f}" '
            f'viewBox="{bx} {by} {bw} {bh}">{body}</svg>', width)


def lockup(theme: str, layout: str) -> str:
    ink, _ = THEMES[theme]
    bird = (SVG / f"trill-bird-{theme}.svg").read_text()
    word = (SVG / "trill-wordmark.svg").read_text().replace("#0d3654", ink)
    word_h = 100.0
    if layout == "horizontal":
        bird_h = word_h * 1.35
        bird_svg, bird_w = nested(bird, 0, 0, bird_h)
        word_svg, word_w = nested(word, bird_w + 22, bird_h - word_h - bird_h * 0.1, word_h)
        w, h = bird_w + 22 + word_w, bird_h
    else:
        bird_h = word_h * 1.6
        _, (_, _, bw, bh) = inner(bird)
        _, (_, _, ww, wh) = inner(word)
        bird_w, word_w = bw * bird_h / bh, ww * word_h / wh
        w = max(bird_w, word_w)
        bird_svg, _ = nested(bird, (w - bird_w) / 2, 0, bird_h)
        word_svg, _ = nested(word, (w - word_w) / 2, bird_h + 18, word_h)
        h = bird_h + 18 + word_h
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w:.2f} {h:.2f}">'
            f"{bird_svg}{word_svg}</svg>\n")


def nothing_playing() -> str:
    """Artwork for "nothing playing": the pale wren on the navy tile."""
    bird, _ = nested((SVG / "trill-bird-dark.svg").read_text(), 0, 0, 1)
    bird = re.sub(r'^<svg x="[^"]*" y="[^"]*" width="[^"]*" height="[^"]*"',
                  '<svg x="20" y="20" width="60" height="60"', bird)
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">'
            f'<rect width="100" height="100" fill="#0d3654"/>{bird}</svg>\n')


def png(src: Path, dest: Path, width: int, background: str | None = None) -> None:
    args = ["inkscape", str(src), "--export-type=png", f"--export-filename={dest}", f"--export-width={width}"]
    if background:
        args += [f"--export-background={background}", "--export-background-opacity=1"]
    subprocess.run(args, check=True, capture_output=True)


def padded(svg: str, background: str, pad: float) -> str:
    """The SVG on a solid background with `pad` (a fraction of its height) around it."""
    body, (x, y, w, h) = inner(svg)
    p = h * pad
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x - p} {y - p} {w + 2 * p} {h + 2 * p}">'
            f'<rect x="{x - p}" y="{y - p}" width="{w + 2 * p}" height="{h + 2 * p}" fill="{background}"/>{body}</svg>')


def main() -> None:
    (SVG / "trill-nothing-playing.svg").write_text(nothing_playing())
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        for theme, (_, background) in THEMES.items():
            out = ROOT / theme
            out.mkdir(exist_ok=True)
            for size in SIZES:
                png(SVG / "trill-icon.svg", out / f"app-icon-{size}.png", size)
                png(SVG / f"trill-bird-{theme}.svg", out / f"icon-{size}-transparent.png", size)
            for layout, width in (("horizontal", 1600), ("stacked", 1000)):
                svg = lockup(theme, layout)
                path = SVG / f"trill-logo-{layout}-{theme}.svg"
                path.write_text(svg)
                png(path, out / f"logo-{layout}-transparent.png", width)
                framed = tmp / f"{theme}-{layout}.svg"
                framed.write_text(padded(svg, background, 0.25))
                png(framed, out / f"logo-{layout}-background.png", width)
        # Preview: both themes side by side.
        light, dark = (lockup(t, "horizontal") for t in THEMES)
        lb, (_, _, w, h) = inner(light)
        db, _ = inner(dark)
        pw, ph, pad = w * 2 + h * 0.8 * 2, h * 3.2, h * 0.4
        # The icon goes in as an image: nesting its SVG twice would duplicate clip IDs.
        icon_png = (ROOT / "light" / "app-icon-512.png").as_uri()
        icon, icon2 = (f'<image href="{icon_png}" x="{x - h * 0.6}" y="{h * 1.7}" width="{h * 1.2}" height="{h * 1.2}"/>'
                       for x in (pw / 4, pw * 3 / 4))
        preview = (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {pw} {ph}">'
                   f'<rect width="{pw / 2}" height="{ph}" fill="{THEMES["light"][1]}"/>'
                   f'<rect x="{pw / 2}" width="{pw / 2}" height="{ph}" fill="{THEMES["dark"][1]}"/>'
                   f'<svg x="{pad}" y="{pad}" width="{w}" height="{h}" viewBox="0 0 {w} {h}">{lb}</svg>'
                   f'<svg x="{pw / 2 + pad}" y="{pad}" width="{w}" height="{h}" viewBox="0 0 {w} {h}">{db}</svg>'
                   f"{icon}{icon2}</svg>")
        (tmp / "preview.svg").write_text(preview)
        png(tmp / "preview.svg", ROOT / "Preview.png", 1600)


if __name__ == "__main__":
    main()
