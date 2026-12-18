# Trill listening guide

[Set up a server](src/content/docs/server.md) · [Android](src/content/docs/android.md) · [Android TV](src/content/docs/tv.md)

![Trill showing the music library](src/assets/library.webp)

- [Add a room and group players](src/content/docs/rooms.md)
- [Set up scrobbling for each listener](src/content/docs/preferences.md#scrobbling)
- [Listen to books at bedtime](src/content/docs/books.md)
- [Connect Home Assistant](src/content/docs/home-assistant.md)
- [Use Docker](src/content/docs/containers.md)
- [Troubleshoot discovery and playback](src/content/docs/troubleshooting.md)

## Browse the searchable site

Run these commands from the repository root with Node 24.

```sh
cd docs
npm ci
npm run dev
```

Open [the guide](http://localhost:4321/docs/). To build from source for
Cloudflare with `docs` as the project root, use `npm ci && npm run build`.
Mount the contents of `dist` at `/docs/`. For a standalone static host serving
from the domain root, use `npm ci && npm run build && mkdir -p site && mv dist site/docs`
and publish `site` so the assets and search index keep their paths.

Only publish the built site. This directory also contains private engineering
notes. Tagged releases do not package the site.
