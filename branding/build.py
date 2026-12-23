#!/usr/bin/env python3
"""Build Trill's logo lockups and PNG exports from the SVG masters in svg/.

Masters (edit these, then run this script):
  svg/trill-icon.svg        round app icon
  svg/trill-bird-light.svg  bird for light backgrounds (black)
  svg/trill-bird-dark.svg   bird for dark backgrounds (white)
  svg/trill-wordmark.svg    "Trill" in Barlow Semi Condensed Bold, as paths

Writes svg/trill-nothing-playing.svg (the wren lit up like a display),
svg/trill-logo-{horizontal,stacked}-{light,dark}.svg, the PNGs in light/ and
dark/, app-icon-android.png and Preview.png. Needs Inkscape on the PATH.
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
    "light": ("#111312", "#c9cdcb"),
    "dark": ("#fff", "#111312"),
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
    word = (SVG / "trill-wordmark.svg").read_text().replace("#111312", ink)
    word_h = 100.0
    if layout == "horizontal":
        bird_h, gap = word_h * 1.7, word_h * 0.42
        bird_svg, bird_w = nested(bird, 0, 0, bird_h)
        word_svg, word_w = nested(word, bird_w + gap, (bird_h - word_h) / 2 + word_h * 0.06, word_h)
        w, h = bird_w + gap + word_w, bird_h
    else:
        bird_h = word_h * 2.2
        _, (_, _, bw, bh) = inner(bird)
        _, (_, _, ww, wh) = inner(word)
        bird_w, word_w = bw * bird_h / bh, ww * word_h / wh
        w = max(bird_w, word_w)
        bird_svg, _ = nested(bird, (w - bird_w) / 2, 0, bird_h)
        word_svg, _ = nested(word, (w - word_w) / 2, bird_h + 30, word_h)
        h = bird_h + 30 + word_h
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w:.2f} {h:.2f}">'
            f"{bird_svg}{word_svg}</svg>\n")


def nothing_playing() -> str:
    """Artwork for "nothing playing": the wren lit up like a Squeezebox's display."""
    bird, _ = nested((SVG / "trill-bird-dark.svg").read_text().replace("#fff", "#7cffe6"), 0, 0, 1)
    bird = re.sub(r'^<svg x="[^"]*" y="[^"]*" width="[^"]*" height="[^"]*"',
                  '<svg x="20" y="20" width="60" height="60"', bird)
    return ('<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100">'
            f'<rect width="100" height="100" fill="#04110f"/>{bird}</svg>\n')


def android_icon(icon: str) -> str:
    """The icon's wren without the disc, for Android's adaptive icon: the phone
    cuts its own shape from the middle two thirds, so the wren runs on past it."""
    body, (x, y, w, h) = inner(icon)
    body = re.sub(r"<clipPath.*?</clipPath>|<circle[^>]*/>", "", body, flags=re.S).replace(' clip-path="url(#trill-icon-round)"', "")
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x - w / 4} {y - h / 4} {w * 1.5} {h * 1.5}">{body}</svg>\n'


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
        (tmp / "android.svg").write_text(android_icon((SVG / "trill-icon.svg").read_text()))
        png(tmp / "android.svg", ROOT / "app-icon-android.png", 768)
        # Preview: both themes side by side.
        light, dark = (lockup(t, "horizontal") for t in THEMES)
        lb, (_, _, w, h) = inner(light)
        db, _ = inner(dark)
        pw, ph, pad = w * 2 + h * 0.8 * 2, h * 3.2, h * 0.4
        icon, icon2 = (nested((SVG / "trill-icon.svg").read_text(), x - h * 0.6, h * 1.6, h * 1.2)[0]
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
