# Listening Guides

Open **Music → Guides** to browse album rankings, song lists and illustrated
stories. A guide keeps the publisher's order, including separate countdowns.
Long guides scroll continuously. Jump by 25-entry ranges or search the
whole guide by artist, title or rank. As you read, the URL follows the
current range and review, including any search and filter. Copy the link
to reopen that review. **Auto-scroll** moves the article for you. Pause
it with the same button or scroll by hand.

Use **Play guide** for the available entries in sequence. The controls below
a review play just that record or start the guide there. Now Playing shows the
entry's notes throughout an album. **End guide** restores lyrics and leaves
the queue playing.

Albums link back to the guides they're in. A rosette on the cover marks an
album with a place in a ranked guide, and a folded map marks one in any other
guide. Point at the mark for the position and the guide's name. The album's
page has the same details, with links to the entry in each guide, and also
lists guides that only include songs from the album. Other editions of a
matched album are marked if they have the same songs. The web interface reads
all of this from `GET /api/tours/albums`.

Missing entries stay visible. Trill offers enabled plugin actions at
`album.missing` with `artist`, `album` and `year`, and at `top_track.missing`
with `artist`, `title` and `album`. The action runs only when you choose it.
A library scan refreshes matches the next time you open the guide.

## Importing

As an admin, open **Import a guide** and paste the first page of a public
HTTPS article. You can also ask Trill to import the URL as a Listening Guide.
The server follows supported gallery pagination and reads static articles
with artist and title headings. It does not run page scripts or use browser
cookies. Select Albums or Songs if the article title is ambiguous. Disable
**Save artwork** to use only library covers.

Some sites require a sign-in or publish their lists in a different layout.
Use **Open guide file** for a JSON file in those cases. Check the counts and
matches after import. Guide pages have no remove button. An admin can remove
an imported guide with `DELETE /api/tours/<id>`, which moves it to
`.to-be-deleted/guides` in Trill's data directory. Remove an existing import
before replacing it.

The built-in assistant and MCP expose `import_guide`. Pass `url` and,
optionally, `kind` (album or song) and `images` (default true). Alternatively,
pass a structured `guide` using the format below, with public HTTPS image
URLs. While `running` is true, call the tool again with just the returned
`job`. The final response includes entry, match and artwork counts or an
error. One import runs at a time.

## On disk

Trill writes each import to `guides/<id>/guide.json` in its data directory,
with images beside the manifest. It also reads those folders at startup.
`GET /api/tours/<id>/download` packages the manifest and images in one
portable `.guide.json` file. Only share material you have permission to
redistribute. Keep imported publisher content outside source control.

```json
{
  "trill_guide": 1,
  "id": "after-hours",
  "title": "After Hours",
  "author": "Example editor",
  "summary": "Two records to wind down with.",
  "stops": [
    {
      "section": "Albums",
      "rank": 1,
      "album": { "artist": "Harbour Lights", "title": "Low Tide" },
      "text": "Listen for the piano coming back on side two.",
      "images": [{ "src": "low-tide.jpg", "credit": "Example photographer" }]
    },
    {
      "section": "Songs",
      "rank": 1,
      "song": { "artist": "The Kites", "title": "North", "album": "Compass" }
    }
  ],
  "sources": [{ "title": "Original list", "url": "https://example.org/list" }]
}
```

- Use a unique id of up to 60 lowercase ASCII letters, digits and dashes.
  Supply a title and 1–1,000 stops. Give each stop an album or a song with
  artist and title. Rank and section are optional. Array order controls playback.
- For songs, the optional album identifies the preferred copy. Albums match
  the album artist and title. Artist aliases apply in both cases. A full
  album plays in disc and track order.
- Guides can also have `subtitle`, `intro`, `outro`, `cover` and `licence`.
  Use `section_intros` to map section names to opening paragraphs.
  Entries accept a heading in `title`, release details in `subtitle`,
  `text` with blank lines between paragraphs, `quote` with `text` and `by`, `url`, and a `detour` flag.
- Images and covers accept `src`, `caption`, `credit`, `licence` and `link`.
  Use a neighbouring JPEG, PNG or WebP file in a directory and a base64
  data URL in a portable file. Limits are 6 MiB per image, 25 MiB of images
  per guide and 40 MiB per upload.

## Compatibility

The Listening Guides plugin retains the `tours` id, switch, API routes and
empty WASM module. Trill still reads `trill_tour` version 1 documents in
`tours/<id>.tour.json` or `tours/<id>/tour.json`. Local guides take precedence
over bundled guides. The original bundled stories and their image licences
are maintained in [trill-tours](https://github.com/TrillPlayer/trill-tours).
