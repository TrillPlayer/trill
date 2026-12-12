# Trill listening guide

[Set up a server](src/content/docs/server.md) · [Android](src/content/docs/android.md) · [Android TV](src/content/docs/tv.md)

![Trill showing the music library](src/assets/library.webp)

- [Add a room and group players](src/content/docs/rooms.md)
- [Listen to books at bedtime](src/content/docs/books.md)
- [Connect Home Assistant](src/content/docs/home-assistant.md)
- [Use Docker](src/content/docs/containers.md)
- [Troubleshoot discovery and playback](src/content/docs/troubleshooting.md)

## Browse the searchable site

Download the docs archive from a [release](https://github.com/TrillPlayer/trill/releases).
In a directory containing a single docs archive, run

```sh
site=$(mktemp -d)
mkdir "$site/docs"
tar xzf trill-v*-docs.tar.gz -C "$site/docs"
python3 -m http.server 4321 --bind 127.0.0.1 --directory "$site"
```

Open [the guide](http://127.0.0.1:4321/docs/). Press Ctrl+C to stop the preview.
To host it elsewhere, mount the unpacked files at `/docs/` on a static host.
Only serve the built files. This directory also holds private engineering notes.

See [Developing](../DEVELOPING.md#documentation) for the Astro and Starlight build.
