# Trill branding

One wren in one colour, a round red app icon, and logo lockups with "Trill"
set in Barlow Semi Condensed Bold. `Preview.png` shows both themes.

## Masters

The SVGs in `svg/` are the source of everything else:

| File | Use |
|------|-----|
| `trill-icon.svg` | Round app icon: favicons, launcher and TV icons |
| `trill-bird-light.svg` | Black wren for light backgrounds |
| `trill-bird-dark.svg` | White wren for dark backgrounds |
| `trill-wordmark.svg` | "Trill" in Barlow Semi Condensed Bold, converted to paths |
| `trill-logo-{horizontal,stacked}-{light,dark}.svg` | Lockups, generated |
| `trill-nothing-playing.svg` | The wren lit up like a Squeezebox's display, generated |

Optimise a new master with [svgo](https://svgo.dev/) and `svgo.config.mjs`,
which keeps the clip-path IDs the artwork depends on:

```sh
npx svgo@4 --config branding/svgo.config.mjs -i new.svg -o branding/svg/trill-icon.svg
```

`build.py` (needs Inkscape) regenerates the lockups, every PNG in `light/` and
`dark/`, `app-icon-android.png` and `Preview.png`. Run it after changing a
master. The web app, both Android launchers and the Home Assistant player use
these files. The listening guide and the separate website repository keep
copies.

`trill-birds.vectorcraft` is the editable source of the original two-colour
wren. The one-colour masters were cut from it.

## Exports

Each of `light/` and `dark/` holds square icons at 32, 64, 128, 192, 256, 512
and 1024 pixels (`app-icon-*` is the round icon, `icon-*-transparent` the
wren), and horizontal and stacked lockups, transparent or on the theme's
background. Use light assets on pale surfaces and dark assets on dark ones.

`app-icon-android.png` is the round icon's wren on its own, running past the
middle two thirds. Android cuts the launcher's shape out of it.

## Typography

Barlow Semi Condensed in three weights: 500 for text, 600 for labels and
names, 700 for headings and buttons. It has no Cyrillic or Greek, so give it a
narrow fallback, as `web/app.css` does. Set nothing in capitals.

`trill-display.woff2` and `trill-display-small.woff2` are the dots of a
Squeezebox's display, for the front panel and nothing else. They hold the same
characters as `src/core/vfd-font.bin`, which Trill sends to a Boom or Classic.
`scripts/update-vfd-font.py` draws all three from Barlow.

Keep the SIL Open Font License (`fonts/OFL.txt`) with any copy of the fonts.
Font source: https://github.com/google/fonts/tree/main/ofl/barlowsemicondensed

## Palette

| Colour | Hex | For |
|--------|-----|-----|
| Putty | `#C9CDCB` | The body of the thing: the sidebar and light backgrounds |
| Black | `#111312` | The front panel, what's chosen, text |
| Red | `#C81E0E` | The app icon, the main button, links |
| Pink | `#F080AE` | The family's things: rule sets and bedtime. Text on it is plum, `#2B0A1B` |
| Aqua | `#7CFFE6` | What's playing now, on black only |

Aqua belongs to the front panel, which stays dark in both themes: the display,
the position, the current line and the current track. `web/app.css` starts with
the full set, including the lighter reds and pinks used after dark.
