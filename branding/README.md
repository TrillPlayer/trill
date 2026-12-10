# Trill branding

The Trill wren comes in two colourways, a round app icon, and logo lockups
with the "trill" wordmark set in Nunito Black (weight 900). `Preview.png`
shows both themes.

## Masters

The SVGs in `svg/` are the source of everything else:

| File | Use |
|------|-----|
| `trill-icon.svg` | Round app icon: favicons, launcher and TV icons |
| `trill-bird-light.svg` | Navy wren for light backgrounds |
| `trill-bird-dark.svg` | Gold wren for dark backgrounds |
| `trill-wordmark.svg` | "trill" in Nunito Black, converted to paths |
| `trill-logo-{horizontal,stacked}-{light,dark}.svg` | Lockups, generated |

The masters are optimised with [svgo](https://svgo.dev/) using
`svgo.config.mjs`, which keeps the clip-path IDs the artwork depends on:

```sh
npx svgo@4 --config branding/svgo.config.mjs -i new.svg -o branding/svg/trill-icon.svg
```

`build.py` (needs Inkscape) regenerates the lockups, every PNG in `light/` and
`dark/`, and `Preview.png`. Run it after changing a master. The web app,
Android, Android TV and the website
([TrillPlayer/trill-website](https://github.com/TrillPlayer/trill-website)) take
their artwork from here.

`trill-birds.vectorcraft` is the editable source of the wren artwork.

## Exports

Each of `light/` and `dark/` holds square icons at 32, 64, 128, 192, 256, 512
and 1024 pixels (`app-icon-*` is the round icon, `icon-*-transparent` the
wren), and horizontal and stacked lockups, transparent or on the theme's
background. Use light assets on pale surfaces and dark assets on dark ones.

## Typography

The included Nunito variable TTF is used in the app and on the web. Keep the
SIL Open Font License (`fonts/OFL.txt`) with redistributed font files. Use
weight 900 for the wordmark, 400–600 for body text and 700–800 for headings.

Font source https://github.com/google/fonts/tree/main/ofl/nunito

## Palette

| Colour | Hex |
|--------|-----|
| Navy (wordmark and wren, light theme) | `#0D3654` |
| Gold (wren, accents) | `#FCAE1F` |
| Cream (wren's breast, dark-theme wordmark) | `#FCF0DF` |
| Ice (text on dark surfaces) | `#DCEFF8` |
| Light background | `#F8F5EF` |
| Dark background | `#101D2A` |
