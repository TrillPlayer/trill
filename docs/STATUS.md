# Status

Where Trill stands: what works, what has only been checked lightly, and
what is known to be wrong or missing. Kept honest on purpose; update it when
something here changes.

*Last updated 10 December 2026.*

## In daily use

Since 2 December 2026 Trill has replaced a Lyrion server in one
household, taking over its address and identity so nothing had to be
reconfigured. It serves:

* about 27,000 music tracks and 261 audiobooks;
* Squeezebox Boom, Receiver and two Radios, squeezelite (Linux and
  piCorePlayer), Chromecasts, and browsers ("play in this browser");
* the Orange Squeeze phone app, a Squeezebox Duet controller, Home Assistant's
  Squeezebox integration, and an LED lyric board (ESP32/Pico W) that follows
  one player.

## What has been built

Beyond the LMS compatibility layer described in the README:

**Since 3 December** (not yet written up in detail below)
* Home Assistant names the server "Trill" (from `serverstatus prefs:libraryname`)
  instead of its IP address, and discovery answers the `VERS` tag HA asks for.
* A plugin system: Wasm guests with a permission-checked HTTP broker. BBC
  Sounds and Apple Podcasts are bundled. A Spotify plugin was tried and
  removed on 5 December 2026; it's in the git history. See [plugins/README.md](../plugins/README.md).
* Automatic intake from `incoming/` folders, with imports needing a look
  reviewed from the Issues table, and album removal with a restore map. A nested drop
  (`Author/Series/NN - Title/`) becomes one import per book, with the
  creator, series, book number and year read from the folder names.
* Podcasts are known by Apple's collection id (`id<n>`), or `feed:<url>`,
  so links and favourites survive a fresh database. Old numeric ids still work.
* Now Playing links a recorded programme or podcast episode back to its show.
* Moving the queue to a switched-off player turns it on.
* The Android phone app (offline downloads, libtrill player) and the Android
  TV app, both in this repository.
* The standalone Rust SlimProto player, with adaptive network buffering.
* Daily database backups and a size-capped log file.

**Library and audiobooks**
* Audiobooks as their own library, with places kept **per person** (see
  [People](#people)), listening sessions, a bedtime story, and series taken from
  the files' own tags (MP4 `©mvn/©mvi`, ID3 `MVNM/MVIN`, Vorbis
  `MOVEMENTNAME/MOVEMENT`). The books page groups series and authors; each book
  has a synopsis, narrators, an author photo and bio, and a series page with a
  Wikipedia summary.
* An album/book editor that saves to the library at once and writes the tags
  and covers into the files in the background, with a cover
  window: online covers (Apple, Cover Art Archive) with an editable search,
  the previous cover, or a pasted, dropped or chosen image. Only files whose
  tags change are rewritten (temp file + rename), with no library rescan.
  Files that can't be written are listed in Medic and tried again. Opening
  the editor
  reads the details from the library database, not the files, and a book's
  Series field suggests the series already in the library.
* Artwork finder for albums without covers, plus a list of the albums that
  still have none.
* Child-safe marks on books, kept across renames.

**Playback**
* FLAC started part-way through is sent as FLAC from the nearest frame (as
  Lyrion does), not decoded. AAC in MP4 (.m4a/.m4b) goes to players that
  decode AAC (Radio, Touch, squeezelite) as plain AAC, unwrapped without
  decoding. Everything else that a player can't take is decoded.
* Internet radio to a lone Trill player (phone, TV, desktop, Home Assistant):
  MP3 goes as it comes, and AAC-LC at 32 kHz or more (BBC's HLS: 320 kbit/s
  at 48 kHz) goes as the station's own ADTS frames, not decoded. HE-AAC, Ogg
  and rates above what the player takes are converted to 160 kbit/s AAC-LC
  at 44.1 kHz. The worker decides from the first frames, and the player's
  "how it's sent" note says which it did.
* Per-player sound settings for speech: soften voices, even out the volume
  (slow compressor and limiter) and left/right balance, for audiobooks only or
  everything. All three are applied in Trill's own DSP, so any of them decodes
  the stream; players always get the same left and right volume (a
  squeezelite on a mono or joined ALSA mixer can't apply separate gains).
  Changing one restarts what's playing from where it is.
* Slow links: when a player (squeezelite or hardware, not Trill's own apps)
  runs out of audio while playing a library track, Trill restarts the track
  where it was as MP3 at about half the rate (192, 128, 96, 64, 48 or 32
  kbit/s; always 44.1 kHz stereo, which every player can play), waits for more before starting, and steps back up
  one rate after 15 minutes without a stall. Players in a sync group aren't
  restarted. "Off" in the player's Bandwidth setting turns this off.
* "Play in this browser": the server makes a browser tab a player and streams
  its queue as one MP3 stream.
* Keep queue (party mode): playing something adds it to the end instead of
  replacing the queue.
* "More like this" from a queued song (same artist, similar artists from
  the library and Deezer, same genre, same era).
* Players switch on when something is played on them, and switch themselves
  off after 10 minutes on but not playing. Pressing pause or seeking from
  a control app on a switched-off player that isn't playing (an app that
  still shows a finished bedtime story) switches it on and resumes, unless
  parental rules keep it off.

**Web app**
* Now Playing with synced lyrics (also for BBC radio songs), queue with
  drag-to-reorder, and a phone layout (cover and title on top, a Lyrics / Queue
  switch, controls at the bottom, vertical volume).
* Player menu with grouping and move-here as icons, a dot showing whether the
  audio goes to the player as it is or is converted by the server (and why).
* A sidebar showing what the server is working on (scans, artwork, lookups).
* The logo opens and closes the sidebar. Music's own pages sit under it either
  way (as small icons when closed), including Random, which opens the random
  album grid (also on the Music page, by Random picks).
* A Christmas page from 1 to 26 December, with a mix and a "best of".
* A Classical section (shown once the library has classical albums): composers
  by period, a page per composer and per work with every recording and a
  "Play work" button, and programme notes in Now Playing instead of lyrics
  (composer, work, movements, performers, Wikipedia introductions). Albums
  count as classical when half their songs have a classical genre and a third
  have a composer Trill knows; admins can add or remove albums. See docs/src/content/docs/classical.md.
* Top tracks for artists (Deezer), with albums for tracks the library lacks.
  Optionally looked up ahead of time for the whole library.
* "Best of" mixes for an artist, genre, year or decade, or an artist or genre
  within one, ranked by how well known each song is and what the household plays.
  Searching for "best of" suggests them as you type. The assistant can play them too.
* Search finds names however they're punctuated: "us girls" and "u.s girls" both
  find U.S. Girls, and "acdc" finds AC/DC.
* Back/forward keep scroll positions and close open menus and dialogs (asking
  first if an editor has unsaved changes).

**Apps and controllers (Jive menus)**
* My Music holds everything: Christmas (in season), artists (album artists),
  albums, genres, years, new music, random albums, BBC Sounds (straight to the
  chosen stations), Podcasts (straight to your shows), Audiobooks, Favorites
  and search. Audiobooks and Favorites are also on the home menu; Bedtime story
  is under Audiobooks. Every item has an icon (`web/icons/`).
* The + button on a Radio opens a menu in every list, the queue and Now
  Playing: play next, add to queue, add to or remove from Favorites, and for
  songs the lyrics, album and artists.
* Hold a Radio's preset button (1 to 6) to save a song, album, book or station
  to it, and press it to play. Presets belong to the player, and parental rules
  still apply. The Radio shows a popup saying what was queued, saved or refused.
* SqueezePlay `seq_no` is echoed back, which stopped Radios from re-sending
  their volume and power several times a second.
* Players on battery can report it (`battery percent:62 charging:0`, on each
  change and every five minutes). Settings → Devices and the player status show
  the level. The Android app reports the phone's. Squeezebox Radios need the
  TrillBattery applet (`squeezebox-applet/`), which Trill offers in the Radio's
  own installer: Settings → Advanced → Applet Installer → Trill battery
  reporting → Install. The Radio then restarts by itself.

**Displays**
* Boom and Squeezebox 2/3 use server-rendered VFD menus for the music library,
  audiobooks, favourites, BBC Sounds, podcasts, the queue and Now Playing.
  Use the remote arrows or the Boom's turn-and-press knob.
* `/board/<player>/…`: a minimal HTTP/1.0 feed (state line, synced lyrics as
  TSV, raw RGB cover) for microcontroller displays. Between radio songs the
  board gets the station and programme synopsis.

## People

There are people (admin, adult, child) with a picker and optional PIN in the
browser. Audiobook places, podcast subscriptions and progress, and favourites
belong to the person, keyed `u:<id>`.

Browsers identify the person through sign-in. For control apps, an admin can
link multiple IP addresses to a person in Settings → Security → People, using
the recent client list to identify the apps. An unlinked app or Squeezebox uses the
player's "usually listened to by" person, else the last listener, else the
player itself. Admin permissions require sign-in.

Each person has preferences (Settings → Preferences, the only part of
Settings non-admins see), stored per person in the `user_prefs` table as JSON
(`src/prefs.rs`, `GET`/`PUT /api/me/prefs`), not in the config file. Wired:
what clicking a song does, DJ mode and protection for queues they start,
asking before replacing a queue, leaving out explicit songs (hidden from song
lists; on a player it works like baby mode while they're listening), bedtime
(reminder time, when books become bedtime stories, replay and play minutes;
bedtime is personal only, the old per-player minutes were moved to people
once; while a story runs, the web UI and Android app show only Now Playing,
dark, until **Exit** or 6am), theme, start page and the player to control on opening. The
listener's preferences apply on a player. Stored but not used yet ("Coming
soon"): maximum volume and fade in. The sleep timer is set from the queue
(server-side, fades out over the last 20 seconds).

Scrobbling is opt-in for the household and for each listener. The admin
policy lives in `scrobble_services` and personal connections in
`scrobble_accounts`. Trill encrypts reusable credentials with a separate
`trill.scrobble.key`. The group master tracks listening time for library
music. OpenSubsonic reports use their device's listener. A persistent
queue handles retries independently of playback. See
[Scrobbling](src/content/docs/preferences.md#scrobbling).

## Known flaws

Roughly in order of how much they matter.

### Behaviour

1. **Unlinked phone apps use the player's listener.** On shared players this
   can save places and podcasts to the wrong person. IP links work best with
   a fixed address or DHCP reservation.
2. **Restarting the server loses what was playing.** Players come back
   stopped. Resuming restarts the current music track from the beginning
   (audiobooks resume at their place). Chromecasts don't apply the resume
   position at all.
3. **Idle switch-off is fixed at 10 minutes** for every player, including a
   paused audiobook. It isn't configurable.
4. **Transporter display and menus are pending.**
5. **Keep queue + shuffle**: things added while nothing plays are queued but
   not started.
6. **Ogg started part-way through** is still decoded (FLAC, AAC and MP3 are
   passed through). Decoded audio goes to players as FLAC when they take it,
   raw PCM otherwise.
7. **Christmas detection is a heuristic**: genre, album title, or a list of
   title words. It will miss some songs and may catch the odd non-Christmas
   one.
8. **The audiobook library page has outgrown its layout**: one long grid of
   series, author and book tiles. A redesign is planned (home rows such as
   Continue listening and Up next in series, plus a filtered "All books" view).

### Verified only partly, or not at all

Much of the recent web work was deployed without being looked at in a browser
(none was available where it was built):

* the phone Now Playing layout and vertical volume sliders;
* the player menu icons, the stream-type dot, queue drag-and-drop and the
  "more like this" menu;
* the Christmas page, the album/book cover search box, the "albums without
  artwork" list;
* sound settings (soften/even out/balance) now run in Trill's own audio
  worker instead of FFmpeg; unit tests check their effect, but nobody has
  listened to them yet;
* the LED board's cover display for radio without lyrics.

Jive menus were checked by calling the server, not on every app. Orange
Squeeze on one phone stuck at "Loading Menus" for a while on 2 December. The
server was shown to be answering correctly and the phone later worked; the
cause was never found.

### Data

* Two copies of the Stephen Fry Harry Potter books (`Harry Potter - Stephen
  Fry/` and `Stephen Fry/`) are both tagged as the Harry Potter series, so the
  series shows 14 books.
* Some books have no narrator: Impossible Creatures, The Poisoned King, The
  Rose Field, The Lord of the Rings, and nine Famous Five books.
* A BBC Sounds on-demand favourite from Lyrion wasn't carried over.

### Engineering

* **Licence**: GPL-3.0-or-later, decided on 21 December 2026. A few parts have
  other free licences. See [LICENSING.md](../LICENSING.md).
* **Testing**: 42 unit tests, plus an end-to-end smoke test with squeezelite
  (34 checks, passing on 5 December). There are no tests for the web app,
  the Android apps, or Jive/Cometd behaviour against real clients.
* **Plugins**: BBC Sounds still has host code keyed on its ID (`commands.rs`,
  `http.rs`, `plugins/mod.rs`, and BBC-named functions in `web/app.js`), so
  the plugin boundary isn't general yet.
* **Startup** checks every album for artwork in the background (about a
  minute of file reads on a 2,000-album library).
* `web/app.js` (4,300 lines), `src/core.rs` (3,000), `src/commands.rs` and
  `src/http.rs` (2,000 each) have grown large and would benefit from being
  split.

## Next

1. Audiobook library redesign.
2. Resume what was playing after a server restart.
3. Make the idle switch-off configurable per player.
