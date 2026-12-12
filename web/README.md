# Trill Web

The browser app for Trill. It handles library browsing, player groups, Now
Playing, lyrics, queues, and household settings. Android also packages this
interface with a native bridge for audio, downloads, and network access.

The production server embeds `index.html`, `app.js`, `app.css` and the
branding assets. The app uses the server's JSON-RPC, HTTP and server-sent
events endpoints. There is no JavaScript build step.

## Develop against an isolated server

From the server checkout, start a temporary Trill instance. Add `--music`
with a test library if you need content for playback.

```sh
dev_dir=$(mktemp -d)
printf '[cast]\nenabled = false\n' > "$dev_dir/trill.toml"
cargo run --locked -- --web-dir web --bind 127.0.0.1 \
  --config "$dev_dir/trill.toml" --data-dir "$dev_dir" \
  --http-port 19000 --cli-port 19090 --slimproto-port 13483
```

Open http://127.0.0.1:19000 and reload after editing. Run
`node --check web/app.js` for a JavaScript syntax check. Rebuild the server to
ship the new embedded assets and rebuild Android to update its packaged WebView.

## Cover artwork sizes

Covers come from `/music/<track>/cover_<n>x<n>_m.jpg`, which the server resizes
once and caches by size. Album, series and book tiles offer 300 and 600 pixel
covers through `srcset` (the `coverSrcset` helper) and author mosaics offer
150 and 300, so HiDPI screens get sharp tiles and the cache holds only a few
sizes. `sizes="auto, …"` lets the browser use the tile's laid-out width; it
needs `loading: "lazy"` set before `src` and `srcset` in the `h()` attributes,
or Chrome picks a cover before layout and fetches the larger one at every
density. Album and book pages use a 440 pixel hero (2x its 220 pixel box).

The random album grid (`random-grid.js`) draws on a canvas at the screen's
density (up to 3x, and at most 4096 pixels across). It decodes each cover at
the cell's size in device pixels, in 64 pixel steps up to 600, and fetches the
300 or 600 pixel cover to match. Decoded covers share a 48 MB budget; when the
covers on screen would not fit it, they are decoded a step smaller.

Use the [Trill branding guide](../branding/README.md) for the light and dark
palettes, typography, and artwork.

The public website is maintained separately from the embedded web app.
