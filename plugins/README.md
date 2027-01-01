# Trill plugins

Open **Settings → Plugins** to browse the bundled catalogue. Installing a
package makes it available to configure. Enabling it requires an administrator
to grant the permissions listed by that package. Disabling or removing it
revokes those permissions. Its preferences and saved media references are
kept for a later reinstall.

The catalogue ships with the server. Each provider's manifest declares its
supported API version, navigation, permissions, and allowed HTTPS hosts.
WebAssembly guests have bounded memory and execution fuel. Trill provides no
WASI imports. The guest can make limited HTTP GET and POST requests through
the Trill broker, which checks the active grant, hosts, DNS addresses, and redirects.
The separate media permission lets Trill use approved stream and artwork
addresses. The host owns player commands, parental checks and configuration.

## Radio providers

A provider can declare `navigation.live`, `navigation.recorded`, or both.
Live providers supply `stations` and `resolve` operations and a stable
`source_prefix`. Stations can supply a `default` flag. Listeners can choose
their own stations, or follow the provider defaults and administrator selection.
These choices are per listener and provider and do not change station favourites.

Recorded providers supply `browse` shelves and `search` results with programme
IDs, titles and artwork. The `episodes` operation returns a show's episodes
with approved stream URLs. The optional `programme_art` operation supplies
artwork when a feed or episode lacks it. Providers can mark shows and episodes
explicit so the host can filter them and enforce rules on playback.

## Private plugins

A plugin that isn't bundled goes in the data folder, one folder each:
`~/.local/share/trill/plugins/<id>/` holding `manifest.json`, `<id>.wasm` and
optionally `icon.png`. Trill loads them at startup. They're marked "Private"
in Settings → Plugins and start off until an admin enables them. Keep their
source wherever you like; nothing about them goes into this repository.

Hosts in `http_hosts` must resolve to public addresses. A plugin that talks
to a service on the home network lists that host in `lan_hosts` as well; it
may then resolve to a private address (never loopback). The enable dialog
says so.

## Actions: buttons in Trill's interface

A plugin adds buttons to named places with `actions`. Each action lists its
`places`, a `label`, an `icon` (`download`, `add`, `search`, `send`, `star`)
and an optional `form` of the same fields as plugin settings. Text defaults
can use the item's details, as in `"{artist} {album}"`; the person sees the
form filled in and can change it before sending. Actions are admin-only
unless `"admin_only": false`.

| Place | Where | Context |
|---|---|---|
| `top_track.missing` | An artist's top track that isn't in the library | `artist`, `title`, `album` |
| `related_artist.missing` | A similar artist not in the library | `artist` |
| `album.missing` | One of an artist's records not in the library | `artist`, `album`, `year` |
| `artist` | An artist's page header | `artist`, `artist_id` |
| `album` | An album's page header | `artist`, `album`, `album_id`, `year` |
| `book` | An audiobook's page header | `author`, `title`, `album_id`, `year` |
| `search.empty` | A search that found nothing | `query` |

Trill calls the plugin with `{"operation": "action", "action", "context",
"values", "settings"}`. It answers `{"message": "..."}`, which is shown to the
person, or an error. To let the person choose (which release to download, say)
it answers `{"message": "...", "choices": [{"label", "detail", "values"}]}`
instead (up to ten): Trill lists them, and picking one runs the action again
with the form's values plus that choice's `values`. Every action is written to the audit log. Places are
listed by `GET /api/plugins` (`action_places`); new ones are added to
`ACTION_PLACES` in `src/plugins/mod.rs` and a `pluginActions(place, context)`
call in the web UI.

## Songs played on demand

A plugin with `"tracks": true` can play songs Trill doesn't have. An action
with `"plays": true` (icon `play`, no form) finds the song and answers
`{"tracks": [{"key", "title", "artist", "album", "duration_ms", "art"}]}`;
Trill queues the first as `plugin:<id>:track:<key>` on the person's player
and plays it now, keeping the rest of the queue.

`"track_page": "https://example.com/watch?v={id}"` in the manifest is where
people can see a song, with `{id}` for its key. The activity log links to it.

Nothing is fetched until the song is about to play. Then Trill calls
`{"operation": "fetch", "id": key, "settings"}`, and the plugin answers
`{"url", "ext", "size"}`: an address on one of its `stream_hosts` and the
format (`m4a`, `webm`, `mp3`, `ogg`, `opus` or `flac`). Trill downloads the
audio whole, in ranged pieces, into `cache/plugin-tracks` in the data folder
and plays it from there like a file, so seeking and synced rooms work.
`[plugins] track_cache_mb` caps the cache; the songs played longest ago go
first. Players whose rules turn off internet radio don't play these either.

If a plugin has another source available, it can include `"retry_on_403": true`
in its fetch reply. On an HTTP 403 from the audio server, Trill discards
the partial file and repeats the fetch operation once with `"retry": true`.
The new URL must also match `stream_hosts`. The download starts at byte zero.

An admin can keep a song that's playing (**Keep** on Now Playing). Trill asks
the plugin for `{"operation": "details", "id", "known"}`, which answers the
song's album tags: `title`, `artist`, `album`, `album_artist`, `year`,
`track`, `tracks` and a full-size `art` on one of its `media_hosts`. The
person checks and changes them, and Trill writes the cached audio, without
re-encoding, with those tags and the cover into
`<music folder>/<album artist>/<album>/<NN> <title>.m4a` (Opus as `.opus`, with
the cover beside it as `cover.jpg`). The library picks it up like any new file.

## Data providers

Content providers (BBC Sounds, Apple Podcasts) add things to play. Data
providers add information about what you already have. A data provider's
manifest lists what it `provides` (for now `lyrics`) and what its service
learns from each lookup (`sends`). It can ask for settings, including API keys,
through `fields`. Keys are kept by Trill and never sent back to the browser.
A field with `"builtin": "NAME"` uses an application key built into Trill
while it's empty. Those come from a file outside the repository,
`$TRILL_BUILD_KEYS` or `~/.config/trill/build-keys` (`NAME=value` lines), read
by `build.rs`; without it the field just needs filling in. A field with
`"header": "Authorization: Token {}"` is sent as that header (`{}` is its
value) on requests to the hosts in its `header_hosts` (every host when
omitted), for services that want a token rather than a key in the URL.

For each kind of data, **Settings → Library → Where Trill looks things up**
sets which providers Trill asks, numbered in the order they're asked. A
provider left out is never asked, and **Look things up online** turned off stops every lookup. For most
kinds the first answer wins and answers are never mixed. `album_details` is
put together from every provider instead: each field comes from the highest
provider that has it, so a lower one only fills gaps, and Trill records which
provider gave each field. For `artwork`, the first sure match is used
automatically, and choosing a cover by hand shows every ticked provider's
options. Installing a provider doesn't add it to an order, so it can't quietly
change where your data comes from. Files in your music folders always win over
every provider: existing `.lrc` and `.txt` lyrics are used first.

Kinds of data, and what each answer looks like:

| Kind | Input | Answer |
|---|---|---|
| `lyrics` | `artist`, `title`, `album`, `duration_ms`, `loose` | `{"lrc", "plain", "instrumental"}` |
| `genres` | `artist`, `album` | `{"genres": [names, most fitting first]}` |
| `artwork` | `title`, `artist`, `book`, `query` | `{"options": [{"title", "artist", "year", "thumb", "url", "score"?}]}` |
| `top_tracks` | `artist`, `aliases` | `{"tracks": [{"title", "plays"?, "album"?}]}` |
| `best_tracks` | `artist`, `aliases` | `{"tracks": [{"title", "plays"?, "listeners"?}]}`, best known of all time, best first |
| `related_artists` | `artist`, `aliases` | `{"artists": [names]}` |
| `artist_albums` | `artist`, `aliases` | `{"albums": [{"title", "released", "type" (album, ep, single, compilation), "cover", "url", "explicit"}]}` |
| `artist_search` | `query` | `{"artists": [{"name", "image", "fans", "url"}]}` |
| `artist_bio` | `artist`, `author` | `{"text", "url", "image"?}` |
| `artist_photo` | `artist`, `author` | `{"image", "url"}` |
| `album_info` | `artist`, `album` | `{"text", "url"}`; `"## Heading"` lines mark sections |
| `album_details` | `artist`, `album` | `{"released", "label", "catalogue", "country", "format", "type", "genres", "styles", "credits": [{"role", "names"}], "rating": {"average", "votes", "of"}, "url"}`, any of them |
| `series_info` | `name` | `{"text", "url"}` |
| `catalogue` | `media` (`music` or `audiobook`), `term` | `{"editions": [{"title", "artist", "year", "narrator", "description", "url"}]}` |

`aliases` lists the artist's other names, set by hand or learnt earlier
("KoЯn" for the library's "Korn"). Use them to pick the right artist when a
service has several with similar names: Deezer, for example, holds a little
known "Korn" beside the band.

`titles` holds up to three of the artist's songs in the library, and
`artist_ids` the id Trill has kept for them on each service, by plugin id: use
yours instead of searching. A `top_tracks` provider can return `artist_id` with
its `tracks` to have it kept. When a chart has next to none of the songs the
library has by the artist, Trill asks once more with `"by_songs": true`. Find
the artist by `titles` then, and return the page's own `artist_name` too, or
null when the songs don't agree. `"guest": true` says those songs are on other
artists' albums, so only trust a page with a similar name. That finds artists who were renamed or are
filed under another name ("Prince & The Revolution" under "Prince").

Return null when there is nothing. Trill decides which covers and editions
match; a provider only reports what its service found. Image URLs must be on
the manifest's `media_hosts`. `request_gap_ms` in the manifest spaces out
requests to suit the service's rate limit. When a service refuses (429 or 503)
or says its allowance is used up, Trill sends that host nothing more until the
time in `Retry-After` or the rate limit headers, or for a minute if it gives
none. Lookups in between fail straight away with 429.

The bundled providers share `common/guest.rs`. Each builds with its own
`build.sh`: [LRCLIB](lrclib/), [MusicBrainz](musicbrainz/), [Apple
catalogue](apple-catalogue/), [Wikipedia](wikipedia/), [Deezer](deezer/),
[Discogs](discogs/), [Open Opus](openopus/) and [ListenBrainz](listenbrainz/).

An artist page's top tracks offer two charts. **Popular now** (`top_tracks`,
Deezer) follows recent plays and is refreshed monthly (weekly for new artists). **Best known**
(`best_tracks`) is shown first and kept for 90 days: Open Opus answers for
composers with the works it marks popular or essential, and ListenBrainz
answers for everyone else with all-time listen counts. It finds the artist
from a few of their songs in the library (`titles` in the input), falling
back to a MusicBrainz name search. ListenBrainz needs a free user token, entered in the provider's
settings. Without one, the page shows the Deezer chart alone.

**Look things up ahead of time** (`charts_ahead`, off by default, as it sends
every artist, album and book name to these providers) fetches all of this for the
whole library in the background. Similar artists come first (with biographies and
photos), then both charts and each album's `album_popularity`, then records,
credits, album introductions and book descriptions. Guests with fewer than five
songs don't get Best known. A pass runs hourly for whatever is new or due, one
lookup every two seconds. When a service fails it waits a minute, then two,
then four, or longer if the service asks, and leaves the rest for the next pass
after five failures in a row or when asked to wait more than 15 minutes.
An answer a provider failed on is asked for again after an hour.
`GET /api/charts` reports the coverage.
The Best of mixes rank songs with these charts.

Introductions are saved in Kodi-style `artist.nfo` and `album.nfo` files when
Trill can tell which folder is the artist's or album's. An NFO already there is
read first, and an NFO Trill didn't write is never changed. Trill's own are
marked with a `<trill>` element, which also records where each piece came from
and how the album was imported (each file's original name). Every answer,
including introductions read from NFOs and lookups that found nothing, is also
kept in `metadata.db` in the data folder. A page seen before shows what's kept
at once, however old, and stale entries are refreshed in the background. Found
album articles and credits are refreshed after a year, misses after a week to a
month. Trill checks kept introductions against their NFOs in the background, so
an edited NFO shows on the next visit. When several providers answer one
lookup (album credits, cover art), Trill asks them all at once.

A `lyrics` operation receives `artist`, `title`, `album`, `duration_ms` and
`loose` (a song outside the library, such as on the radio). It returns
`{"lrc", "plain", "instrumental"}` or null. Trill saves what it gets as sidecars
next to the music, or in its own `lyrics.db` (Settings decides). Changing that
setting only affects new downloads.

When someone chooses lyrics by hand, the input also has `"all": true`, and
`query` when they search for other words. Return every match then, best first, as
`{"options": [...]}`, each with the fields above and the record's `title`,
`artist`, `album` and `duration_ms`. A provider that ignores `all` and gives its
one answer still works.

### LRCLIB

[LRCLIB](lrclib/) looks up lyrics, timed where possible, on lrclib.net.
Rebuild it with `./plugins/lrclib/build.sh`.

## BBC Sounds

[BBC Sounds](bbc/) is the first bundled provider. The plugin owns the station
and programme queries, feed parsing, stream selection, and broadcast metadata.
Trill renders its catalogue in the browser and existing Squeezebox menus.
BBC Sounds appears under both **Radio → Live** and **Radio → Recorded**.
Live stations play from each stream's master playlist, so Trill picks the
rendition for each player: the best its connection carries (320 kbit/s AAC-LC
at home), preferring ones the player decodes as they come. Trill's own players
decode AAC-LC and HE-AAC v1 and v2.

BBC programme pages include catch-up episodes, and station cards open
the available past schedules. Subscribe to a programme to keep it on your
**Radio** overview alongside your stations and listening progress. The BBC
Sounds tab opens with the server's station selection, which starts with Radios
1 through 6. Administrators can connect a BBC
account in **Configure → BBC sign-in** using their BBC email and password.
Trill keeps the BBC session to renew access and discards the password after
sign-in. Availability follows the BBC catalogue and account session.
BBC's published programme warnings are treated as content advisories by
the recorded-programme rules. Live radio has its own separate access setting.

A new install starts with BBC available to install from the catalogue.
Saved BBC station links resolve through the plugin whenever it is enabled.

The checked-in Wasm lets the server build with its normal Rust toolchain. To
edit the provider, install the WebAssembly Rust target and rebuild it from
the source and lockfile in this directory.

```sh
rustup target add wasm32-unknown-unknown
./plugins/bbc/build.sh
cargo build --release --locked
```

## Apple Podcasts

[Apple Podcasts](apple-podcasts/) appears under **Radio → Recorded**.
The guest fetches Apple directory search results, charts, and show ratings
using the configured storefront. Trill keeps RSS feed parsing, subscriptions,
favourites, listening progress, and playback in the host. Existing podcasts
and queue entries retain their IDs. The provider starts enabled on a new install so
podcasts work out of the box.

Rebuild the guest with `./plugins/apple-podcasts/build.sh`.
