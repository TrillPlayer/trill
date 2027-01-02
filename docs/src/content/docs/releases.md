---
title: What's new
description: The main changes in each Trill release.
---

## v0.1.17

### Announcements, queue and players

- The announcement window has a menu of players at the top, a talk button that
  lights up with your voice, a display to type on, and the soundboard beside
  them on a wide screen. What happened to a message appears as a passing note.
- The queue's controls share one row beside its heading, on phones too. Repeat
  is a menu, and so are protecting, saving, clearing and restoring a queue.
- The volume icon shows how loud the player is, and bedtime has a bed.
- Choosing a player opens the same kind of dialog on every screen.
- On a computer, volume is the same pop-over as on a phone. The mouse wheel
  works over it and its button.
- Every dialog now closes when you press outside it, press Escape or go back,
  and asks first if that would lose changes. Headings and buttons stay in view
  while the middle scrolls. Saves that take a moment finish behind a closed
  dialog, which comes back if they fail.

### Bedtime and audiobooks

- When a bedtime story starts, one bar shows what played last time, from when
  you last touched it, so you can find the place you remember.
- Bedtime can start from when you usually fall asleep, counted from when you
  last touched the player, rather than a set time before the book stopped.
  Buttons under the bar play from 5, 10 or more minutes in, and one press
  keeps the place you find for every night. Starting again after the book has
  finished goes back instead of playing its last seconds.
- **Edit book** asks for each part's author only when they differ, and both
  editors ask for discs only when there are several.
- Press and hold a book’s cover to start it over, forget your progress, go to its
  author or add it to **Favourites**. Menus for books, albums and songs show the
  author or artist under the title.

### Your phone on its side

- Turn your phone on its side for a layout made for it. The player is a column
  on the right, and the page’s title, tabs and search share one row, so there’s
  much more room for your music. Now Playing fills the screen, with the cover and
  controls beside the lyrics or the queue, and in the Android app it’s dark right
  to the edges.

### Lyrics and favourites

- **Choose lyrics** when a song has the wrong words. Use the song’s menu, or the
  button under the lyrics on Now Playing. Trill looks them up again and lists
  what it finds, marking explicit words. An album’s menu does the same for all its
  songs. You can also choose no lyrics, or go back to the ones you had before.
- The assistant can look up and change a song’s or an album’s lyrics.
- Add artists, audiobooks, genres, years, saved playlists, streams and plugin
  songs to **Favourites**, as well as songs, albums, stations and podcasts. Use
  an item’s menu, its page, the queue or Now Playing. A favourite audiobook
  carries on where you left it.
- **Favourites** suggests what you play a lot. To add a station by its address,
  go to **Radio → Internet Radio**.

### Radio, podcasts and Activity

- Clicking a radio programme or podcast episode plays it, as a song does, with
  the same press-and-hold and right-click menu. The choice of what a click does
  is gone, and so are the unfinished volume limit and fade-in preferences.
- Live station cards show more of the programme description, using the card's
  full width.
- **Activity** names the programmes, stations, podcasts and plugin songs that
  were played and links to them. A **What was played** filter leaves out
  everything else, close volume changes are one entry, and the Trill app is
  named as the device its commands came from.
- Going back to **Activity** from something you opened in it keeps your filters
  and your place.
- Players stay in **Settings → Devices** while they're switched off, with when
  they were last seen. Open one to change its settings or see its
  **Activity**, which now names players that aren't connected too. A
  disconnected player can be forgotten from its settings.

### Also

- Opening an album from a genre shows only the songs with that genre first, with
  a button for the whole album.
- The logo opens and closes the side menu, and Music’s own pages stay in it.
- Import a Listening Guide from the button at the top right of Guides.
- Right-click menus stay open in Firefox on Linux.
- Christmas leaves the menus on 27 December.

## v0.1.16

### Guides and awards

- Albums show their place in your Listening Guides. A small rosette on the
  cover marks an album from a ranked list, such as the 500 greatest albums.
- The album’s page gives its position and links to that entry in the guide. It
  also links to guides that include songs from the album.

### The phone app uses less battery

- Playing by itself, your phone uses Android’s power-saving audio and talks to
  Trill less often. In a group it still keeps close time with the other players.
- Pausing lets go of the phone’s audio output, and the app rests while its
  screen is out of sight.
- There can be a short gap in the sound when the phone joins or leaves a group.

### Bedtime

- While a bedtime story runs, Trill shows only Now Playing, in the dark theme,
  until you exit.

### Finding something to play

- Search for “best of” and part of an artist, a genre, a year or a decade to
  get a mix. They combine, as in “best of 80s rock”.
- The DJ leans towards artists similar to the ones in the queue.
- Trill can look up popular songs and similar artists for your whole library
  in the background. Turn it on in **Settings → Plugins**.

### Now Playing on your phone

- Radio stations, audiobooks and podcasts have large, centred art. With lyrics,
  music shows a small cover beside the title.
- **Next** and **Previous** start a player that has stopped.

## v0.1.15

### A new look

Trill now matches its website: putty and black, with one red button. The
player stays dark in both themes, and shows the song in the dotted letters of
a Squeezebox’s display.

- The Boom and Classic use the same letters. They now have accents, for names
  such as Björk and Sigur Rós.
- The wren, the menu icons and the app’s icon on your phone and TV have been
  redrawn.
- The **Maximum age** box in a rule set, which had been squeezed to nothing,
  is back.

### On your phone and TV

- The Android phone app has a demo. Choose **Try the demo** on the connect screen
  to look round without a server.
- The Android phone app no longer opens to a blank screen where Android System
  WebView is version 111 to 113. With anything older, it asks you to update it.
- The TV app once again shades an album’s songs by how popular they are. The
  shading disappeared in 0.1.9.
- On the TV, long names end in “…” instead of losing their last word, and
  lyrics go back to the right line when you skip.
- Now Playing on your phone no longer overlaps itself while you’re offline.

### Announcements

- Typed announcements are spoken more slowly. Choose a **Speaking speed** in
  **Settings → Announcements**.
- The quiet ends of words are no longer trimmed from announcements.

## v0.1.14

### Announcements

- Push to talk sends as soon as you let go. Drag to the bin to discard.
- The window stays open for your next message, and lists players in two columns.
- You can announce through remote access too, not only on your home network.
- A phone that’s away from home can play an announcement if you choose it by
  name. **All players** leaves it out.

## v0.1.13

### Announcements

- A walkie-talkie button sends a message to your players. Hold it to talk, or
  type and let Piper say it. You can listen on your own device first.
- Music and radio play on quietly under the message, then come back up.
  Audiobooks and podcasts pause and carry on from the same place.
- Only signed-in people at home can announce. Adults can by default, and an
  admin chooses for each person.
- Players with a bedtime book or sleep timer running are left alone unless an
  adult says otherwise.
- Set up Piper and choose a voice in **Settings → Announcements**. See
  [Announcements](/docs/announcements/).

## v0.1.12

### Volume

- Volume sliders now change the sound while you drag, instead of waiting
  until you stop.
- Trill Player 0.1.11 for Home Assistant makes volume changes take effect
  almost straight away. Some sound cards used to lag by several seconds.

### On your phone and TV

- The app is a much smaller download, because it no longer includes library
  code it doesn’t use.

### Players that stay in sync

- There’s an experimental setting for Squeezeboxes that drop a moment of sound
  while playing MP3s in a group. Set `squeezebox_pcm` to `true` under
  `[sync]` to send them uncompressed audio. It’s untested and may not help.

## v0.1.9

### Squeezebox Radio

- The **+** button now works on every list, the queue and Now Playing, so you
  can add to favourites or play something next.
- Hold a preset button to save what you’re looking at or listening to.
- The Favorites menu shows your favourites. It was always empty before.
- The Radio’s Applet Installer offers **TrillBattery**, which tells Trill how
  charged the Radio’s battery is.

### Players that stay in sync

- Trill steers its own players continuously instead of in steps, so they
  drift apart less.
- Players that paused at slightly different moments now resume level. Trill
  also learns how long each of its players takes to start.
- Songs in MP3 now stay closer together at track changes in a group with a
  Squeezebox. Trill sends that group FLAC. Set `decode_mp3` to `false` under
  `[sync]` to turn this off.
- Switching a Squeezebox off no longer holds up the rest of its group.

### On your phone and TV

- The app says at the start that it’s a client and needs a Trill server, and
  the phone app links to the setup guide.
- It links to the [privacy policy](https://trillplayer.com/privacy/).
- **Share phone audio** explains more clearly where the sound goes.
- You can get the app and its updates [through F-Droid](https://trillplayer.com/fdroid/).
- **Settings → Devices** shows the battery level of players that report it,
  including your phone.

## v0.1.8

### Classical has its own library

Classical now sits beside Music and Audiobooks as a separate library. Add
your classical folders as `classical_dirs` in `trill.toml`. The folder
decides what is classical, so Trill no longer guesses from genres and
ignores marks you set on albums before. Music’s shuffles and mixes leave
classical out. The DJ stays in the library you started from.

- Admins can choose **Move to Classical** on an album. Trill moves its
  folder and keeps its history and analysis.
- **Performers** lists the orchestras, conductors and soloists you have,
  with the composers they play most. **Discover** shows your top performers.
- Classical music dropped into your incoming folder goes to Classical.
- **Christmas** gathers festive music from both libraries.

### Bigger artwork

Albums, books, podcasts, playlists, genres, years and BBC programmes now open
under full-width artwork, as artist pages do. Composer pages lay out like
artist pages, and works open under their composer’s portrait.

### Better top tracks

- Composers and bands have a **best known** list that links to the whole work
  or the song in your library.
- Top tracks match a composer’s pieces by work, catalogue number and
  movement, and no longer show another composer’s music by mistake.

### On your phone and TV

- There are now two Android downloads. `trill-v0.1.8-android.apk` includes
  Google Cast. `trill-v0.1.8-android-foss.apk` leaves out Google’s
  proprietary library. Both install over the app you have.
- Both are now release builds instead of debug builds.
- The phone’s volume buttons show a volume slider when you control a room.

### Licence and fixes

- Trill is free software under the [GPL, version 3 or later](https://github.com/TrillPlayer/trill/blob/v0.1.8/LICENSING.md).
- Artist and Christmas pages open faster on repeat visits.
- If a library folder is missing or empty during a scan, Trill keeps its
  songs instead of losing them.

## v0.1.7

### One work, every recording

How many recordings of Beethoven’s Third Symphony do you have? Open
**Classical → Works** and search for Beethoven. Trill brings the recordings
together, even when one album calls it *Symphony No. 3* and another uses
*Symphony 3*. Pick a performance to play all its movements in order.
**Now Playing** shows programme notes and highlights the
current movement.

- **Discover** can pick a work you’ve never played, show you composers by
  era or suggest well-known works missing from your collection.
- Browse by form, from concertos to film music. A composer’s page brings
  their works, recordings and artist credits together.
- Classical appears when your library has classical albums. They stay in
  **Music** too. Use an album’s **⋯** menu to correct Trill’s choices.

### Give the DJ a steer

Want to hear one song without spending the rest of the evening listening to
songs like it? Open **DJ** beside search and choose **Don’t follow**. The
song stays in the queue. You can also pin a suggestion, favour or exclude a
genre, or nudge the energy up or down if you’ve analysed your music.
Your choices apply to this queue. **Random albums** is still a tap away
in the DJ panel and under **Random** in the sidebar.

### Find something to play

- **Listen now** puts personalised mixes alongside albums you’ve started.
  You can pick up unfinished albums and audiobooks where you left off.
- **Listening Guides** now support whole albums as well as individual
  tracks. Read along as you listen and follow the credits straight to the
  artists and albums in your library.
- Search by composer or put a phrase in **"double quotes"** to skip spelling
  correction. An artist’s top tracks now find more of your songs, even
  when titles differ in punctuation, spacing or subtitles.
- The player and queue stay in reach as you browse. Look for **Favourites**
  in the navigation menu. DJ and Classical have new icons.

### On your phone and TV

- **Share phone audio** sends sound from other Android apps to a room or
  group. Sign in as a household adult on your home network and open the
  player picker on Android 10 or later. Some apps block audio sharing.
- A phone playing on its own uses its downloaded copy, so the track keeps
  playing if the connection drops. In a group it streams to stay in sync.
- Android TV’s **Browse** menu once again shows your library alongside
  Tours. **Baby mode** sits beside DJ in **Queue**. Turning it on removes
  explicit tracks and keeps new ones out. The TV also loads Nunito again.

### Server updates and fixes

- The optional [Linux streamer](https://github.com/TrillPlayer/trill/blob/v0.1.7/docs/src/content/docs/server.md#keep-playing-through-restarts)
  keeps local music playing through a Trill restart. Radio, casting and
  remote playback still pause.
- Artist and album pages show saved information while Trill refreshes it
  in the background.
- Fixed a crash when writing accented titles to ID3v1 tags. Saving a cover
  now removes the album from the Medic’s **No cover** list straight away.

## v0.1.6

### Scrobbling for each listener

Play an album in the kitchen and group it with the living room. Each song
counts once in your listening history. When someone else takes over, their
plays go to the accounts they connected.

- **Choose the services for your household.** In **Settings → Security →
  Scrobbling**, an admin can allow Last.fm, Libre.fm, ListenBrainz or a
  self-hosted server such as Maloja. All four start off.
- **Connect your own accounts** in **Settings → Preferences → Scrobbling**.
  You can pause one service while keeping the others running. OpenSubsonic
  apps can also report plays for their assigned listener.
- **Keep your history when a service goes offline.** Trill queues plays
  and retries temporary failures. Turning a service off in Security clears
  its unsent plays for everyone and keeps accounts connected.

Trill encrypts service tokens and the Last.fm shared secret. To restore
connections, keep a secure copy of `trill.scrobble.key` from the server's
data directory separately from your database backups.

[Set up scrobbling](https://github.com/TrillPlayer/trill/blob/main/docs/src/content/docs/preferences.md#scrobbling)

## v0.1.5

### Highlights

- **Use your favourite Subsonic app.** Browse Trill's music, take an album
  offline and star a song on your phone to find it in Trill's favourites
  when you get home.
- **Send phone audio to a Squeezebox.** AirPlay and AriaCast can turn a
  room or a group of rooms into a destination on your phone. Both are
  experimental and off by default.
- **Hand a Chromecast queue to Trill on Android TV.** Start an album on
  the TV's Cast entry and the paired Trill app can take over the queue.
- **See why a room is falling behind.** Live graphs put sync drift,
  latency, throughput and buffer levels together on the player's page.

**One change you'll notice after upgrading.** Clicking a title now asks
what to do, even if you used the old **Play from here** default. To go
straight back to one-click playback, choose **Settings → Preferences →
Clicking a title or play button → Play from here**.

### Your music in OpenSubsonic apps

In **Settings → Devices → OpenSubsonic**, an admin can create a login
for each app on behalf of an adult listener. Use an API key or the supplied
username and app password. Keep your Trill PIN for Trill.

- Browse artists, albums, genres and songs, see cover art and follow
  lyrics where available. This connection gives the app access to music
  only. Books and podcasts stay in Trill.
- Stream or download original files, seek within a track, or ask Trill for
  a lower-bitrate MP3 stream on a slower connection.
- Star songs and albums, edit private music playlists and save a queue
  with your position in it. Your app queue is separate from the rooms at
  home. Apps can also report plays for your listening statistics.
- See what an app is playing in the player picker when it reports progress.
  Playback controls stay in the app, so it can't join a room group.
- Check when each device last connected, rename it or revoke its login
  without disconnecting your other apps. Revoking access leaves any music
  already downloaded on the device.

[Connect a Subsonic app](https://github.com/TrillPlayer/trill/blob/main/docs/src/content/docs/opensubsonic.md)

### Casting in both directions

- **From your phone.** Open a player in **Settings → Devices** and turn
  on **Enable casting**. Pick the room by name in AirPlay on iPhone or
  iPad, or use **Send** in AriaCast on Android. When you're done, disconnect
  and press Play in Trill to return to the room's queue.
- **To a group.** Every player must allow casting. Trill refuses the
  session if a member has parental controls, baby mode, a blocking timer
  or a bedtime story in progress. Only enable receivers on a trusted
  network. Anyone on that network can send audio without signing in.
- **To a network speaker.** Enable AirPlay or AriaCast discovery in
  **Devices** and restart Trill. Compatible speakers appear in the player
  picker and play individually. AirPlay speakers that require a PIN,
  password or Apple Home invitation aren't supported.
- **To Android TV.** Pair the Trill app with the same server first. On
  supported TVs, Trill remembers the link between Chromecast and the
  native player, which keeps its name and settings. If the app can't take
  over, Trill tries its web receiver and then the standard Cast receiver.

[Set up casting and check compatibility](https://github.com/TrillPlayer/trill/blob/main/docs/src/content/docs/rooms.md#airplay-ariacast-and-chromecast)

### A closer look at each room

- **Devices** puts the selected room and its sync group first. See the
  current song, player address, connection quality, playback state and
  volume together. **Show Offline** brings back disconnected players.
- Open a connected player and choose one, five or ten minutes of
  **Playback diagnostics**. Point at a drop in buffer level to check
  what happened to throughput and latency at the same moment.
- For grouped rooms, see how many milliseconds a player is ahead or
  behind. The reference player shows its offset from the furthest member.
- Check the incoming and outgoing audio formats and see when Trill
  plays a stream directly, decodes it or converts it for the player.

### Everyday listening

- **Ask** offers four choices for songs, audiobook chapters, radio
  programmes and podcast episodes. Play from here, play just this item,
  play it next or add it to the end of the queue. Pick a favourite in
  Preferences to skip the question.
- **Play from here** on an episode follows the list through the last
  loaded episode. Clicking a track already in the queue still jumps to it.
- Under **Music**, **New** shows the latest additions without changing
  your usual album sort. **Random** opens the wall of album covers.
  **Christmas** appears alongside them in season.
- Playlist tools sit above the queue. The sleep timer, repeat, DJ and
  baby mode sit below it. Repeat one has a clearer “1” on the button.

### Smaller changes and fixes

- Devices shows players straight away while the Songboard list loads.
  Trill checks for Songboard releases nightly or when you press **Check
  for updates**. It downloads and verifies the files when you update a board.
- Medic puts **Start scan** or **Start album scan** beside the scan
  status. The buttons to accept changes, write files and retry outstanding
  work appear there when needed. Bulk actions still cover the whole library.
- The sleep timer countdown keeps ticking after the queue opens.
- A lone player stops waiting after two minutes if an internet stream
  never starts and no audio arrives. One stalled room won't stop a group.
- YesPlayMusic can page through songs even when it leaves the empty
  search field out of its request.
- Tours are ready for the first page request after a server restart.

### For people building Trill

- Incremental builds share more request handling code and embed web
  assets as static data. Cargo can keep intermediate files on an SSD
  while leaving the executable in the checkout.
- Updated the Rust audio, networking and database libraries. HTTPS
  requests now use the system certificate store.
- The AirPlay receiver uses shairplay with its default FairPlay feature.
  See the [upstream provenance notice](https://github.com/metaneutrons/shairplay-rust/blob/main/docs/fairplay-provenance.md)
  before redistributing builds.
- Updated the Android build tools, Media3 and OkHttp. The APK builds
  against Android SDK 37 and still targets SDK 36.
- Updated the documentation site dependencies and GitHub Actions used
  for tagged builds.

## v0.1.4

### Highlights

- **Setup wizard with a move from Lyrion.** A new install opens a wizard for
  the server name, the first admin and your library folders. It can bring
  over Lyrion's server identity, players, sync groups, queues, favourites,
  presets, playlists, play counts and ratings, read from Lyrion's files or
  from a running Lyrion.
- **No more FFmpeg.** Trill decodes, converts and encodes in its own sandboxed
  audio worker. Decoded audio reaches players as FLAC.
- **Better AAC radio.** Players that decode AAC get plain AAC-LC radio as it
  comes, byte for byte, and Trill's own players take HE-AAC v1 and v2 too.
  BBC live stations play their 320 kbit/s AAC-LC stream, and Trill picks the
  best HLS stream each player's connection carries.
- **Preferences for each person.** Settings opens at Preferences, which every
  listener can use: what clicking a song does, DJ mode, theme, start page,
  bedtime times and leaving out explicit songs.
- **Sleep timer and personal bedtime.** A moon button under the queue sets a
  timer from 15 to 90 minutes or to the end of the song or chapter, and the
  player fades out over its last 20 seconds. Bedtime times now belong to
  the listener rather than the player.
- **Songboard setup from Settings.** Plug a Songboard in over USB and install
  it from the browser. Boards appear under Devices, update in one click from
  the latest Songboard release, and follow the player you choose for them
  with no restart.
- **Medic workspace for admins.** One Scan and fix list with a switch for
  each library check, identification of recordings by their audio with
  AcoustID, automatic publishing of inbox imports, and imported track
  analysis to drive DJ mode.
- **Home Assistant player 0.1.9.** A power switch that turns an amplifier or
  other entity on and off with the player, AAC and HE-AAC decoding, steadier
  playback through Home Assistant OS audio and on Raspberry Pi, and a small
  settings page.
- **A friendlier phone layout.** A floating mini player you can swipe to skip
  tracks, a players list that grows out of it, and a finger-sized scrubber on
  Now Playing.
- **Lyrics over TV MilkDrop.** Four scrolling lyric rows and a compact track
  card over the visualiser.
- **Library settings you can edit.** Change library settings in the browser,
  saved into `trill.toml`, with a Restart now button.
- **Safer away from home.** Through the relay, a paired device sees only the
  sign-in page until someone signs in, wrong PINs lock accounts, and the
  assistant can reach music only.

### Fixes

- A grouped player that is switched off and on again, or reconnects, now
  rejoins at the group's place in the track instead of the start.
- Balance works on every player, including squeezelite on a mono or joined
  mixer, where full right used to sound centred and full left was silent.
- A player that keeps running out of audio steps down to a smaller stream,
  and steps back up after 15 quiet minutes.
- Low-bandwidth MP3 is always 44.1 kHz joint stereo.
- Jivelite shows one My Music, and radio and podcast artwork appears in Now
  Playing and the radio menus.
- Players recover native playback after a server restart, standby radios
  stay off during a power refresh, and restarts no longer wait for long
  background work.
- Running workers carry on after a rebuild replaces the server binary.
- The web app stays signed in when the server is briefly out of reach.
- Players unused for 30 days are forgotten (180 days for players with their
  own settings, never for players with parental controls).
- Parental limits can cut a bedtime story short, baby mode refuses explicit
  songs instead of queueing and skipping them, and explicit songs are marked
  in the queue.
- Bedtime players sit behind a divider in the player picker.
- A newly saved `cover.jpg` wins over an older `cover.png`.
- Top tracks find the right artist on Deezer, using aliases.
- Blank Various Artists songs form one singles album across folders.
- A bad AcoustID key no longer fails every lookup, and the real error is
  shown.
- The album and book editors open from the database without reading the
  files, and the Series field suggests existing series.
- Issues rows are fixed in place, and album and book names link to their
  pages again.
- Home Assistant's player discovery names the server Trill.
- Android phone app: no volume button on the mini player, and the players
  list has its own footer again.
