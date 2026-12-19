# Tours

Guided tours of an album or an artist. Starting a tour plays its songs from
the library in order. While it plays, Now Playing shows the story of each
song, with photos, where the lyrics would be.

The plugin is only the switch: Trill itself does the work, so `tours.wasm` is
an empty module. Turn the plugin off and the Tours menu, pages and API go
away.

## Where tours come from

- **Bundled:** in `tours/`, built into Trill.
- **Added:** in the data folder's `tours/`, either as `<id>.tour.json` or as
  a folder `<id>/tour.json` with its photos beside it. A folder is easier to
  write by hand. An added tour with the same id replaces a bundled one.

Admins add a tour with **Add a tour** on the Tours page. Tour pages have no
share or remove buttons. `GET /api/tours/<id>/download` returns a tour as one
file. An admin can remove an added tour with `DELETE /api/tours/<id>`, which
moves its file to the data folder's `.to-be-deleted/tours`.

## The format

```json
{
  "trill_tour": 1,
  "id": "ok-computer",
  "title": "OK Computer",
  "subtitle": "Radiohead, 1997",
  "author": "Trill",
  "summary": "A sentence or two for the list of tours.",
  "intro": "Paragraphs, separated by blank lines. Shown on the tour's page and with the first song.",
  "outro": "Shown with the last song.",
  "cover": { "src": "cover.jpg", "caption": "…", "credit": "…", "licence": "CC BY-SA 2.0", "link": "https://…" },
  "stops": [
    {
      "song": { "artist": "Radiohead", "title": "Airbag", "album": "OK Computer" },
      "title": "The stop's heading",
      "text": "Paragraphs, separated by blank lines.",
      "quote": { "text": "…", "by": "Thom Yorke" },
      "images": [ { "src": "didcot.jpg", "caption": "…", "credit": "…", "licence": "…", "link": "…" } ],
      "detour": false
    }
  ],
  "sources": [ { "title": "OK Computer, on Wikipedia", "url": "https://…" } ],
  "licence": "How the writing may be shared."
}
```

- `id` is lower-case letters, numbers and dashes.
- An image `src` is a file name beside `tour.json`. In a single-file tour it
  is a `data:image/jpeg;base64,…` URL. Images must be JPEG, PNG or WebP.
- A stop's song is matched in the library by artist and title. `album`
  chooses between copies; without it, a studio album is preferred, then the
  earliest. `detour` marks a song from outside the tour's subject.
- Songs the library doesn't have are listed before the tour starts and then
  skipped.
- A tour ends when something else replaces or clears the queue, or with
  **End the tour**.

Give every photo its credit and licence, and use only photos you're allowed
to share.

## Where tours come from

The tours bundled here are built in the [trill-tours](https://github.com/TrillPlayer/trill-tours) repository, with the scripts that make them and the licence of every photo. Change them there and copy `dist/*.tour.json` here.
