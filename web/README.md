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

Use the [Trill branding guide](../branding/README.md) for the light and dark
palettes, typography, and artwork.

The project website is in its own repository,
[TrillPlayer/trill-website](https://github.com/TrillPlayer/trill-website).
