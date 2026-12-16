---
title: What's new
description: The main changes in each Trill release.
---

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
  with no restart. Trill looks up the latest release's version each night,
  or when you press **Check for updates**, and downloads its files only when
  you update a board.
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
