# Trill plugins

Open **Settings → Plugins** to browse the bundled catalogue. Installing a
package makes it available to configure. Enabling it requires an administrator
to grant the permissions listed by that package. Disabling or removing it
revokes those permissions. Its preferences and saved media references are
kept for a later reinstall.

The catalogue ships with the server. Each provider's manifest declares its
supported API version, navigation, permissions, and allowed HTTPS hosts.
WebAssembly guests have bounded memory and execution fuel. Trill provides no
WASI imports. The guest can make limited HTTP GET requests through the Trill
broker, which checks the active grant, hosts, DNS addresses, and redirects.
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

## Data providers

Content providers (BBC Sounds, Apple Podcasts) add things to play. Data
providers add information about what you already have. A data provider's
manifest lists what it `provides` (for now `lyrics`) and what its service
learns from each lookup (`sends`). It can ask for settings, including API keys,
through `fields`. Keys are kept by Trill and never sent back to the browser.

For each kind of data, **Settings → Plugins → Data providers** sets which
providers Trill asks, in order. The first answer wins, and answers are never
mixed. Installing a provider doesn't add it to an order, so it can't quietly
change where your data comes from. Files in your music folders always win over
every provider: existing `.lrc` and `.txt` lyrics are used first.

Kinds of data, and what each answer looks like:

| Kind | Input | Answer |
|---|---|---|
| `lyrics` | `artist`, `title`, `album`, `duration_ms`, `loose` | `{"lrc", "plain", "instrumental"}` |
| `genres` | `artist`, `album` | `{"genres": [names, most fitting first]}` |
| `artwork` | `title`, `artist`, `book`, `query` | `{"options": [{"title", "artist", "year", "thumb", "url", "score"?}]}` |
| `top_tracks` | `artist` | `{"tracks": [{"title", "plays"?, "album"?}]}` |
| `related_artists` | `artist` | `{"artists": [names]}` |
| `artist_bio` | `artist`, `author` | `{"text", "url", "image"?}` |
| `artist_photo` | `artist`, `author` | `{"image", "url"}` |
| `album_info` | `artist`, `album` | `{"text", "url"}` |
| `series_info` | `name` | `{"text", "url"}` |
| `catalogue` | `media` (`music` or `audiobook`), `term` | `{"editions": [{"title", "artist", "year", "narrator", "description", "url"}]}` |

Return null when there is nothing. Trill decides which covers and editions
match; a provider only reports what its service found. Image URLs must be on
the manifest's `media_hosts`. `request_gap_ms` in the manifest spaces out
requests to suit the service's rate limit.

The bundled providers share `common/guest.rs`. Each builds with its own
`build.sh`: [LRCLIB](lrclib/), [MusicBrainz](musicbrainz/), [Apple
catalogue](apple-catalogue/), [Wikipedia](wikipedia/), [Last.fm](lastfm/)
(needs an API key, and Last.fm now limits its API to Pro accounts) and
[Deezer](deezer/).

Introductions are saved in Kodi-style `artist.nfo` and `album.nfo` files when
Trill can tell which folder is the artist's or album's. An NFO already there is
read first, and an NFO Trill didn't write is never changed. Trill's own are
marked with a `<trill>` element, which also records where each piece came from
and how the album was imported (each file's original name). Other lookups are
cached in `metadata.db` in the data folder.

A `lyrics` operation receives `artist`, `title`, `album`, `duration_ms` and
`loose` (a song outside the library, such as on the radio). It returns
`{"lrc", "plain", "instrumental"}` or null. Trill saves what it gets as sidecars
next to the music, or in its own `lyrics.db` (Settings decides). Changing that
setting only affects new downloads.

### LRCLIB

[LRCLIB](lrclib/) looks up lyrics, timed where possible, on lrclib.net.
Rebuild it with `./plugins/lrclib/build.sh`.

## BBC Sounds

[BBC Sounds](bbc/) is the first bundled provider. The plugin owns the station
and programme queries, feed parsing, stream selection, and broadcast metadata.
Trill renders its catalogue in the browser and existing Squeezebox menus.
BBC Sounds appears under both **Radio → Live** and **Radio → Recorded**.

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
