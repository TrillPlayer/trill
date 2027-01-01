# Developing Trill

[Overview](README.md) · [Android](android/README.md) · [TV](android-tv/README.md) · [Container builds](packaging/docker/README.md) · [Licensing review](docs/licensing/README.md)

## Tagged builds

Initialise the shared engine with `git submodule update --init slimproto-player`.
Use `python3 packaging/version.py --set 0.1.11` for the next patch, review
the changed manifests and lockfiles, and add a `## v0.1.11` section of
highlights and fixes to the [What's new](docs/src/content/docs/releases.md)
page, which becomes the release notes. Then commit. Push the branch before
pushing a matching tag such as `v0.1.11`. Only numeric vMAJOR.MINOR.PATCH
tags start the release workflow. The top-level Cargo manifest supplies the
version. Android versionCode is major × 1,000,000 + minor × 1,000 + patch.
Player library and HAOS versions are independent.

A release draft contains ten downloads. Two Android APKs (one with Google Cast, one without),
three Debian packages per architecture and one Linux bundle per architecture.
The bundle holds all three executables at its root, with notices and source
materials under `doc/`. SHA-256 checksums appear in the release notes.

The Android job signs the APK after Gradle completes. Only that step receives
the repository Actions secret `TRILL_DEBUG_KEYSTORE_B64`. It contains a base64
JKS with the standard Android debug alias. If you change the keystore's
password, set `TRILL_KEYSTORE_PASSWORD` too, as a secret here and in the
environment for `push.sh`. The signing script checks the pinned certificate
fingerprint and fails if the key changes. Every release uses this key, on
GitHub, F-Droid and Google Play, so keep a protected backup.

The bundle for Google Play isn't a download. The last job sends it to the
internal testing track. If Google refuses it, the GitHub release still stands
and you can re-run that job. Put `[skip play]` in the message of the tagged
commit to leave Google Play out.

After the release is published, add it to
[Trill's own F-Droid repository](android/README.md#publishing).
See [publishing the Android app](android/README.md#publishing).
Local Gradle builds still use the developer's debug key. Before installing
on a household phone or TV, follow the [signed update procedure](android/AGENTS.md#updating-olis-phone-or-tv).

Each Linux runner tests its native images before uploading them to GHCR.
The publishing job checks the exact download set and both image architectures,
then publishes a prerelease. Images use the numeric version without the
leading v. Keep package visibility private until explicitly approved.
Uploads are retried, since one failure would otherwise rebuild a whole job. If a
job still fails, retry it against the existing draft. No deployment runs on a tag.

For local packaging on Ubuntu 24.04, install Rust, build-essential, CMake,
pkg-config, libpulse-dev, libasound2-dev, Python 3.11+, dpkg-dev and Docker.
Run `cargo fetch --locked` for the root, player and relay manifests, then
`packaging/build-debs.sh` and `packaging/linux-images.sh`. The server build
excludes local provider credentials.

GitHub creates source archives automatically. Its archives omit submodule
contents. For a full checkout use `git clone --recurse-submodules --branch TAG
https://github.com/TrillPlayer/trill.git`. Alternatively, unpack the pinned
player source linked in the release notes into `slimproto-player/`.

## Documentation

Use Node 24. Run `cd docs && npm ci && npm run dev` and open
`http://localhost:4321/docs/`. Run `npm run build` to generate `docs/dist/`
for hosting at `/docs/`. Only the curated pages under `docs/src/content/docs/`
enter the site. The engineering notes outside that tree stay private.

## Quick start

For player, Android and HAOS builds, initialise the [player engine](https://github.com/TrillPlayer/trill-slimproto-player) with `git submodule update --init slimproto-player`.


```sh
cargo build --release --locked
./target/release/trill --music /srv/music --audiobooks /srv/audiobooks
```

Replace the example paths with your library folders. Omit `--audiobooks`
if you only want music. Open [localhost:9000](http://localhost:9000/) on the
server or `http://<host>:9000/` from another device on your home network.
With LAME installed (Debian package `lame`), select **This browser** in the
player picker to listen through the current tab.

Squeezebox hardware and squeezelite discover Trill on the local network.
Existing Squeezebox apps connect on port 9000 as they would to LMS.

| Port | Purpose |
|------|---------|
| 3483 TCP/UDP | SlimProto player control + discovery |
| 9000 TCP | Web UI, JSON-RPC (`/jsonrpc.js`), Cometd (`/cometd`), audio streams, artwork |
| 9090 TCP | Telnet CLI |

### Configure your server

Run `trill --help` for command-line options. Pass `--config /etc/trill.toml`
to use a settings file. If the file is missing and the location is writable,
Trill creates a documented template. Uncomment only what you want to change
to keep getting improved defaults in later versions.

| Command | Purpose |
| --- | --- |
| `trill --print-config` | Print the documented defaults for your version |
| `trill --config <file> --check-config` | Check effective settings, their sources, typos and renamed options |

See the [example configuration](contrib/trill.toml) and [systemd service](contrib/trill.service).

Trill sends compatible audio directly to the player and does everything else
in its own sandboxed audio worker (`src/audio/`): decoding (Symphonia,
rusty_aac for HE-AAC, wavicle for WavPack, ape-decoder for APE), resampling,
sound settings, AAC and FLAC encoding, and re-wrapping. It doesn't use
FFmpeg. Install `lame` for browser playback, bandwidth-saving MP3 and MP3
conversions. See [media isolation and parser tests](docs/media-security.md)
for the Linux sandbox settings.

Trill logs to standard error unless `[log] file` is set, in which case it
writes that file and caps its size. It backs up its database once a day into
`<data_dir>/backups` and keeps the newest seven (`[backup]`).

## Listening with Trill

### People and parental controls

* **Parental controls per player**: rule sets with explicit-content blocking,
  genre block/allow lists, artist blocks, maximum volume, listening schedules,
  daily limits, audiobook age ratings, podcast and radio controls, and
  scheduled off-times. Locked
  players can only be changed by an admin. A rule set can let explicit music
  through while a signed-in adult is in charge: they started what's playing
  from their own device. That ends when someone starts something without
  signing in, or the player stops, runs out of music or switches off.
* **Explicit songs**: a song is explicit when an admin marks it so (album
  editor), otherwise when its file is tagged explicit, otherwise when its
  lyrics use a word or phrase from `lyrics.explicit_words`. A clean tag beats
  the lyrics, because lyrics sites give radio edits the uncensored words.
  Songs are checked when their lyrics are saved, and songs added to a queue
  without lyrics get them looked up straight away. Changing the word list
  rechecks the library at the next start.
* **People**: admins, adults and children. Each browser says who is using it
  (picker, optional PIN); audiobook places, podcasts and favourites belong to
  the person, whichever player they use. In Settings → Security → People, an
  admin can link several fixed IP addresses to a person, including addresses
  chosen from recent control clients. JSON-RPC, Cometd and CLI requests from
  a linked address use that person when there is no signed-in session. Admin
  permissions require sign-in.

### Music and multi-room playback

* **Multi-room sync** with lock-step starts, clock estimation from round
  trips, and drift correction. Groups persist across restarts, and there's a
  per-room delay for outputs with extra latency. Trill players report their
  output cursor so the server can compensate for clock drift and stalls. The
  first player in the group that can be timed leads. A following Trill player
  is steered by its rate (`core/sync/steer.rs`): the server smooths the
  comparisons, learns the difference between the two clocks and cancels it,
  and allows for the seconds a change takes to be heard. Errors over 60 ms
  get one hold or skip. Each is checked: if two have no effect, the rate does it all.
  Holds and skips are logged at info level ("sync hold", "sync catch-up").
  Resuming staggers the players by how far apart they stopped. How early a
  Trill player comes in when it starts or joins is learned per leader and
  allowed for next time ("came in"), until the server restarts.
  Squeezebox firmware and Symphonia trim encoder padding from MP3s by
  different rules, up to 80 ms apart per track, so a group with a Squeezebox
  gets MP3s decoded here and sent as FLAC (`stream::level`, `sync.decode_mp3`).
  `sync.squeezebox_pcm` sends the Squeezeboxes raw PCM instead.
* **Gapless playback**, crossfade, ReplayGain (track/album/smart), sleep timer.
* **DJ Mode** adds similar songs as the queue runs low. Each queue can
  override the player default. The header's DJ button opens a panel that
  explains and corrects the steering (`djsteer ?` explains it; pin, drop,
  genre and energy corrections live in the queue context as `queue::Steer`).
  Similar artists come from `similar::prepare`, off the playback thread; a
  queue waits up to five seconds for them before the DJ adds songs. Baby Mode removes explicit songs from the
  current queue when enabled and keeps them out of automatic selections.
  Asking to play or queue an explicit song is refused with an error (the web
  UI shows it as a toast); explicit songs among others, such as on an album,
  are left out. Any that reach the queue another way are skipped. The web
  queue marks explicit songs with an E badge.
* **Play counts and ratings** stored by path, so they survive rescans. The
  household's **Recently played** albums appear below Random picks in My Music.
* **Lyrics** use `.lrc` sidecars for timed lines and `.txt` for plain text.
  Trill can look up missing or untimed lyrics on LRCLIB and save the result
  alongside the music. An admin can choose a song's lyrics by hand, or have
  none (`GET` and `PUT /api/tracks/{id}/lyrics`; the assistant has
  `lyrics_options` and `set_lyrics`). A choice replaces the song's sidecars,
  and automatic lookups then leave it alone. What it replaced is kept in
  `lyrics.db` and offered again.

### Radio, podcasts and audiobooks

* **Favourites** include internet radio stations and `.pls` or `.m3u` playlists.
  Library items other than songs are saved by id (`trill:album:N`, `artist`,
  `genre`, `year` and `playlist`; see `commands/favourites.rs`). `favorites
  suggest` lists what the listener has put on at least twice in 90 days, from
  the activity log's `item` column.
* **Internet radio** from the [Radio Browser](https://www.radio-browser.info/)
  directory, turned on by an admin under Radio → Internet Radio. Anyone allowed
  live radio can search it by name and filter by genre, country, language and
  quality (bit rate or codec), sorted by popularity, trends, listens, quality
  or name. Admins add stations, or any stream URL, to the household's list,
  which keeps each station's logo, genres and quality, and appears on the Radio
  overview and in search alongside selected BBC live stations. Stream URLs can
  point to MP3 or AAC audio, `.pls`/`.m3u` playlists, or HLS (`.m3u8`).
* **Podcasts** can be added by RSS feed URL under Radio → Podcasts.
  Subscriptions and progress follow the listener. Apple Podcasts discovery is
  optional.
* **Audiobooks** as a separate library (never mixed into music), grouped into
  series (from the files' own series tags) and authors, with synopses,
  narrators and author bios. Each person's place in every book is kept, and
  each listening session, so you can resume from an earlier night.
* **Bedtime story**: one action (in the web UI, or on a Squeezebox Touch/Radio
  /iPeng home menu) replays the last 20 minutes from last time, plays on for
  100 more, then fades out and switches the player off. Both are adjustable per
  player.
* **BBC Sounds** is available in Settings → Plugins. It supplies live
  stations, programme details, and podcast episodes for the web app and
  compatible Squeezebox menus. See [Trill plugins](plugins/README.md).

### Players and displays

* **Chromecast and Google Cast devices** are found automatically and
  shown alongside Squeezeboxes in every app, with their own queue, volume and
  parental rules. They can't join sync groups (Cast has no sample-accurate
  timing).
* **Shared buffering for internet sources**: a group fetches each radio
  stream or podcast once; every member plays from the same buffer, so grouped
  radio is genuinely in sync and late joiners come in at the right moment.
* **Play in this browser**: any browser tab can become a player.
* **Sound settings per player** for speech (soften voices, even out the
  volume, balance), for audiobooks only or everything.
* **Displays**: a tiny plain-HTTP feed (`/board/<player>/…`) for
  microcontroller lyric boards.
* A modern **web UI**: library, audiobooks, radio, podcasts, now playing with
  synced lyrics and a reorderable queue, players and groups (with sync
  health), player settings, people and household rules, and a tag/cover editor
  that writes to the files.

## How parental controls are enforced

Rules attach to a *player*, not an app, so a child can't get around them by
switching apps:

1. **Hard enforcement (server side).** Every item is checked against the
   rule sets of every player in the group right before it is streamed.
   Blocked items are skipped; if nothing is allowed, playback stops with a
   message. Volume is clamped at the server. Outside allowed hours, or past
   the daily limit, playback stops and won't start.
2. **Soft filtering.** Library requests that identify the player (all
   Squeezebox apps send the player id) get a filtered view, so blocked music
   doesn't appear in browse or search results at all.

A synced group is held to the strictest rules of its members: a kid's room
joined to the living room will never receive blocked music.

## Compatibility

Tested end to end (see `scripts/smoke-test.py`) with squeezelite 1.9.9:
discovery, playback, seek, pause, gapless, multi-player sync, volume,
JSON-RPC, telnet CLI (incl. `listen`/`subscribe`), Cometd long-polling and
streaming, and the Jive `menu`/`browselibrary`/`status menu:menu` API used by
SqueezePlay devices and menu-driven apps.

| Area | Status |
|------|--------|
| squeezelite, piCorePlayer, WiiM/other squeezelite-based players | Supported |
| Squeezebox Radio, Controller (SqueezePlay) | In daily use (Cometd + Jive menus). Touch untested |
| Squeezebox Boom | Streaming, sync, front-panel and remote navigation, VFD menus and Now Playing |
| Squeezebox 2/3 (Classic) | Remote navigation, VFD menus and Now Playing. Display protocol tested with a simulated player |
| Squeezebox Receiver | Streaming, sync and volume |
| Orange Squeeze | In daily use |
| Squeezer, iPeng, Squeeze Ctrl | Should work via JSON-RPC/Cometd/Jive; not individually verified |
| Home Assistant (Squeezebox integration) | In daily use. Found by discovery; the server device takes Trill's name and each player is a media player with full controls (see below) |
| Material Skin | Not supported (it's an LMS plugin) — use the built-in web UI |

### Home Assistant

To use the audio outputs on an HAOS machine, install the
[Trill Player app for amd64 and arm64](packaging/haos/README.md).
Each output can have its own room name and queue.

Home Assistant's Squeezebox integration talks to the server, not to the
players: it finds Trill by UDP discovery on port 3483, then polls JSON-RPC
(`/jsonrpc.js`) on the web port. Trill appears as a server device named after
`name` in the config (HA still labels its model "Lyrion Music Server", and
titles the integration entry with the server's address). Each connected player
becomes a media player with power, play/pause/stop, next/previous, seek,
volume, mute, shuffle, repeat, grouping and library browsing, plus the server's
library-count sensors.

If Trill took over an old Lyrion server's address, HA may keep two Squeezebox
entries for it, one under the old server's UUID. Both load, and players are
split between them. Keep one (Settings > Devices & services > Squeezebox) and
delete the other, then reload.

### Not implemented yet

* Transporter display and menus.
* LMS playlist commands (`playlists`, `playlist save/load`), alarms and LMS plugins.
  The web app supports per-user saved playlists.
* Cast devices play tracks one at a time (a short gap between tracks).
* ICY "now playing" titles for radio streams; MP3/Ogg started part-way
  through are decoded to PCM (FLAC and AAC are passed through).

## Architecture

```
src/
  library/      SQLite library (WAL, pooled readers, FTS5 search), parallel scanner
                (lofty), parental views, audiobooks and series (books.rs), lyrics,
                artwork, tag and cover editing (tagedit.rs, tagqueue.rs,
                coverqueue.rs), album removal (removal.rs)
  main.rs       startup and shutdown
  shutdown.rs   ending requests that blocking threads wait for (plugins' web
                requests) before the runtime goes
  server.rs     shared server state handed to every task
  config.rs     the TOML config, its documented template and --check-config
  core.rs       single actor owning all player state: playback, gapless, sync groups,
                drift correction, parental enforcement, timers, persistence
  core/         sync engine (sync.rs), audiobooks and bedtime (books.rs), Squeezebox
                displays and VFD menus (display.rs, vfd.rs), network playback
                (network.rs)
  slimproto.rs  player protocol + UDP discovery
  stream.rs     per-player format negotiation: direct passthrough, or a job
                for the audio worker
  streamer/     the streaming daemon (`trill --streamer`): holds player
                connections and serves audio so a server restart isn't heard
                (daemon.rs), the server's link to it (link.rs); see below
  audio/        the sandboxed audio worker: decoders (source.rs), DSP sound
                settings (dsp.rs), jobs and encoders (job.rs), MP4/Ogg muxers
                (mux.rs), chapters (chapters.rs)
  commands.rs   LMS command dispatcher shared by JSON-RPC, CLI and Cometd
  jive.rs       SqueezePlay/Jive menu API
  cometd.rs     Bayeux long-polling/streaming with event-driven subscriptions
  parental.rs   rule sets, schedules, stop timers
  access.rs     who is asking: signed-in person, child devices, locked players
  users.rs      people, sessions, and whose data is whose ("listener keys")
  security.rs   allowed networks/hosts, trusted proxies, player approval
  podcasts.rs   podcast directory, feeds, episodes and progress
  toplists.rs   artist top tracks, bios, series and book info (from data provider plugins)
  toplists/     similar artists, charts and credits for the whole library ahead of
                time, and song scores for mixes (ahead.rs)
  artfetch.rs   finding missing cover art (Apple, Cover Art Archive)
  webplayer.rs  "play in this browser": a tab presented to the core as a player
  board.rs      the /board feed for little displays
  activity.rs   what the server is busy with (the web app's sidebar)
  watch.rs      folder watching; debounced rescans of changed folders
  queue.rs      play queue with LMS shuffle semantics
  fields.rs     LMS `tags:` field rendering
  state.rs      player settings, rule sets, favourites (saved to the database)
  cast.rs       Chromecast bridge: a Cast device presented to the core as a player
  shared.rs     one-fetch-per-group buffer for internet sources
  http.rs       axum router, admin API, artwork; http/mobile.rs for app downloads
  intake.rs     incoming/ folders: metadata research, tagging, publishing (intake/)
  plugins/      plugin catalogue, Wasm runtime and host side of BBC Sounds
                and Apple Podcasts (guests live in /plugins)
  audit.rs      record of admin actions
  backup.rs     daily database backups
  logfile.rs    size-capped log file
web/            the web UI and menu icons (embedded in the binary; no build step)
plugins/        bundled plugin guests (Rust → Wasm) and their manifests
slimproto-player/  standalone Rust SlimProto player (Linux, and the Android engine)
android/        shared Android build, phone launcher and player bridge
android-tv/     TV launcher, UI and visualiser for the same APK
branding/       logos, palette and fonts
```

### The streamer

With `[streamer] enabled = true`, a second process, `trill --streamer`
(contrib/trill-streamer.service), owns the SlimProto port and serves player
audio on its own port (9001). It is small and rarely changes, so a deploy
restarts only the main server.

* Each player frame goes to the server over `streamer.sock` (mode 0600, same
  account only), stamped with its CLOCK_MONOTONIC arrival time, so sync
  timing is exact. The players' millisecond clock (`strm t`) counts from the
  streamer's start, so it carries over a server restart.
* Before a `strm s`, the core registers the stream's `Plan` with the
  streamer, and the request names the streamer's port. Media workers are
  therefore the streamer's children. Live inputs, shared internet buffers
  and internet passthrough stay on the server (`Plan::portable`), as do
  players reached through the relay (the tunnel only reaches the server's
  ports) and in-process players (web player, Cast, AirPlay).
* Every second the core sends a note per player (`core/adopt.rs`): mode,
  current and next item, sent streams and their start offsets. While the
  server is away the streamer sends `strm t` heartbeats, acknowledges native
  players' reports and keeps their events. A reconnecting server gets each
  player back with its note, registered streams and missed events, adopts
  the playing stream and replays the events (a track change, a prefetched
  next stream, an underrun) through the normal handlers.
* The link has a protocol number (`streamer::PROTOCOL`). A server and
  streamer that differ don't talk; `/api/scan` shows `needs_restart`, and
  `scripts/deploy.sh` restarts the streamer only for a new protocol and
  only while nothing is playing. A restarted streamer drops its players
  briefly; they reconnect and the server resumes them where they were.

### Library updates

Trill stores the library, user settings and listening progress in SQLite.
The folder watcher rescans only changed folders, ignoring covers, NFOs and
hidden files. If the watcher loses events, Trill falls back to a full scan.

Saving in the album or book editor updates the library and adds to the
`tag_edits` table in one transaction, then returns without touching a file
(`library/tagqueue.rs`). A worker writes the tags into the files afterwards,
and carries on after a restart. Each file has one row holding every change it
still needs, so the last of several quick edits is the one written. Until a
file has its edit, anything read from it (a scan, the watcher, Medic) has the
edit laid over it. A write that fails is tried again after 30 seconds, then
2 minutes, 10 minutes and every hour, and at each start. `GET /api/tag-edits`
lists what is waiting and what failed; `POST /api/tag-edits/retry` and
`/discard` take `{"paths": [...]}`. The genre tool and Medic still write to
files before they return.

A new cover goes the same way (`library/coverqueue.rs`). The picture is kept
in the database (`cover_images`, with a row in `cover_edits` for each file to
write) and shown from there until the worker has saved it as `cover.jpg`,
with the old one kept as `cover.previous.jpg`, or inside each song when other
albums share the folder. "Previous cover" is the one still on disk while a
new one waits. Changing a cover drops its resized copies and moves the
`covers` version in the `meta` table. Web pages get that in the `hello` and
`library` events and add it to cover addresses, so browsers ask again.

Trill skips files whose tags are already correct, writes each change to a
hidden temporary file, syncs it and renames it into place. It then re-reads
just those files, and the watcher ignores the writes.

### Speed and memory

* The library is SQLite in WAL mode: reads never wait for a scan, memory stays
  small whatever the library size, and changes are transactional.
* Parental views are materialised once per rule set into an `allowed` table
  (for browsing queries) plus an in-memory bitset (for the instant check
  before anything is streamed).
* All player logic runs on one actor task, so sync decisions see a consistent
  view of every member and there's no lock ordering to get wrong. Player
  timestamps are taken at socket read time, not processing time.
* Audio is streamed with bounded buffers (backpressure from the player's
  socket), so memory per stream is a few hundred KB regardless of file size.
* The system allocator is the default; enable the `mimalloc` feature if you
  prefer throughput over ~10 MB of idle RSS.

## Development

```sh
cargo test --locked
node --check web/app.js
scripts/smoke-test.py --quick target/release/trill
scripts/smoke-test.py target/release/trill
```

Quick smoke tests cover library scanning, player connections, CLI, CometD and
Jive menus. The full run also checks playback timing, sync and parental controls.

For frontend work, start a development instance once, then reload the page after
editing the HTML, CSS or JavaScript:

```sh
dev_dir=$(mktemp -d)
printf '[cast]\nenabled = false\n' > "$dev_dir/trill.toml"
cargo run --locked -- --web-dir web --bind 127.0.0.1 \
  --config "$dev_dir/trill.toml" --data-dir "$dev_dir" \
  --http-port 19000 --cli-port 19090 --slimproto-port 13483
```

The default release profile uses incremental compilation. If the checkout is
on a spinning disk and your home directory is on an SSD with space to spare,
Cargo can keep its intermediate files on the SSD while still producing
`target/release/trill` in the checkout. Set this in the shell you build from
and use the same setting for subsequent builds.

```sh
export CARGO_BUILD_BUILD_DIR="$HOME/.cache/trill/build/{workspace-path-hash}"
```

Cargo gives each checkout its own cache. The first build in a new cache
recompiles dependencies. Allow several GB per profile and check usage with
`du -sh "$HOME/.cache/trill/build"` as dependencies and toolchains change.

To build with full link-time optimisation, use
`cargo build --locked --profile release-lto`.
That binary is written to `target/release-lto/trill`.

### Testing AirPlay and AriaCast

Run `CI=1 cargo test --locked --offline casting::tests -- --include-ignored`
with local TCP and UDP sockets available. CI suppresses the AirPlay library's
Bonjour registrations during these loopback tests. They use a temporary
library and test decoded audio reaching a Trill player. Verify discovery,
pairing, reconnects, volume and track changes on actual hardware before
listing a device as supported.

The experimental bridges in `src/casting/` use mDNS for discovery. AriaCast
inputs use TCP 12889 onwards. AirPlay Classic and AirPlay 2 share one
receiver per player starting at TCP 7000, plus negotiated ports. Keep
them inside the LAN.
The AriaCast wire format is stereo 48 kHz signed 16-bit little-endian PCM.
A live group chooses one rate for the session, preserving 48 kHz when
every member takes it. Browser and AirPlay outputs use 44.1 kHz.

The AirPlay receiver uses shairplay with AP2 and its default FairPlay
feature. Review the upstream [provenance notice](https://github.com/metaneutrons/shairplay-rust/blob/main/docs/fairplay-provenance.md)
before distributing builds. The sender uses cidermill-airplay.
