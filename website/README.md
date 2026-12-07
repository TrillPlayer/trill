# Trill project website

A small [Astro](https://astro.build/) site: one page, built to static files
in `dist/`.

```sh
npm install
npm run dev          # http://localhost:4321, live reload
npm run build        # dist/, for the host to publish
```

## Layout

- `src/pages/index.astro`: the page, with the feature grid's cards listed
  at the top.
- `src/components/Shot.astro`: a screenshot shown in the reader's colour
  scheme, resized to WebP at build time.
- `src/components/Picto.astro`: the drawings for features without a
  screenshot.
- `public/assets/`: the font (keep `OFL.txt` with it), icons and the wren.

## Screenshots

Each screenshot is named for what it shows, in `src/assets/screens/` as
`<name>-light.png` and `<name>-dark.png` (or `<name>.png` when the app has a
single theme, like the TV). Retake them all from a running Trill after the
app changes:

```sh
npm run screenshots              # every shot
npm run screenshots -- web-medic # just the ones whose names contain this
```

`scripts/screenshots.mjs` lists each shot with what it should show. The
browser shots open the app as an agent (a token from `agent-tokens`, see
`docs/agent-access.md`), so they need no sign-in and change nothing. The TV
shot is taken over adb, and only when Trill is on the TV's screen.

## Cloudflare Pages

| Setting | Value |
|---|---|
| Framework preset | Astro |
| Root directory | `website` |
| Build command | `npm run build` |
| Build output directory | `dist` |
| Environment variable | `NODE_VERSION` = `24` |

Astro needs Node 22.23.4 or newer. `.node-version` asks for 24, and the
`NODE_VERSION` variable makes sure, whichever build image is in use. npm
comes with Node (npm 11 with Node 24) and needs no setting of its own.
Cloudflare installs the packages from `package-lock.json` before building.
