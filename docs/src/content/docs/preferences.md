---
title: Your preferences
description: Personal settings that follow each person from player to player.
---

Everyone in the household has their own preferences. Open **Settings**: for
most people that is all Settings shows, and for admins **Preferences** is the
first tab, ahead of the household settings.

Preferences are kept on the server for each person, so they apply on every
device and player you use. Changes save as soon as you make them. For DJ mode
and protection, **As each player is set** leaves the player's own setting
(under **Settings → Devices**) in charge.

## Playing from a list

After upgrading from v0.1.4, you may see a menu where a song used to
start immediately. To get that behaviour back, set **Clicking a title
or play button** to **Play from here**.

* **Clicking a title or play button** defaults to **Ask**. Choose whether to play from here, play just this item now, play it next or add it to the queue. This applies to songs, audiobook chapters, radio programmes and podcast episodes. For episodes, **Play from here** follows the list in order through the last loaded episode. Clicking an item in the playing queue still jumps to it.
* **DJ mode for new queues**: keep adding similar music to a queue you start,
  so there are always about ten songs coming up. Pick a few tracks to set the mood. Adding a track steers the next choices. Removing a DJ suggestion discourages similar picks in this queue. The **DJ** button in the header shows and corrects the steering (below).
* **Protect new queues**: a protected queue isn't replaced. What you play
  next goes on the end of it. Use **Protect** beside the queue to turn it off.
* **Replacing a queue**: ask before playing something would replace a queue
  that has music in it.
* **Explicit songs**: leave them out. They're hidden from song lists, and
  skipped on any player while you're the one listening, as in baby mode.
  Songs count as explicit when their advisory tag says so, or their lyrics
  use a word from `lyrics.explicit_words`. If a song has the wrong lyrics, an
  admin can use **Choose lyrics** in its menu, and Trill checks it again.


## Steering the DJ

The **DJ** button in the header lights up when DJ mode is on for the
player's queue. Tap it to see everything steering the songs the DJ adds next,
and to correct it. Corrections belong to the queue: a new queue starts with
none, and **Reset steering** clears them.

The DJ keeps about ten songs coming up after the one playing. Remove any you
don't want: a few seconds after you stop, it adds others in their place.
Steering changes what it adds next, and the songs already queued stay.

* **DJ on / off** turns DJ mode on or off for this queue.
* **Steering from** lists the songs you chose, latest first; the latest
  counts most. **Don't follow** keeps a song in the queue but stops the DJ
  steering from it, and **Follow** undoes that. With nothing chosen left, the
  DJ follows the end of the queue.
* **Its recent suggestions**: **Pin** one you like and the DJ steers from it
  as if you'd chosen it.
* **Genres** shows the genres of the songs it follows, which score higher.
  **+** leans further towards one, **✕** keeps one out entirely, and **Add a
  genre** does either for any genre in the library.
* **Similar artists** lists the artists in your library closest to the ones it
  follows, whose songs score higher too. Trill works them out from genres,
  records they share and what you play together, and from the lists plugins
  provide. **Look things up ahead of time** (Settings → Plugins) fetches those
  lists for the whole library.
* **Energy** nudges the DJ calmer or livelier than your picks, and shows the
  sound it aims for. It needs audio analysis (**Settings → Library →
  Analyse audio**).
* **Removed suggestions** won't come back in this queue, and the DJ avoids
  songs that sound like the latest five. **Allow** lets one back.
* **Also** lists the fixed rules: the era of the song it follows most,
  artists held back for variety, no repeats, and explicit songs left out when
  Baby mode or a parental rule says so.

The panel's **Random albums** button opens the wall of random albums, also
under **Random** in the sidebar.

## Scrobbling

Scrobbling adds songs you play in Trill to your listening history on another
service. An admin first chooses which services to allow under **Settings →
Security → Scrobbling**. They all start off. Then each person can connect
one or more accounts in **Settings → Preferences → Scrobbling**.

* **Last.fm** needs one [application key and shared secret](https://www.last.fm/api/account/create)
  for the Trill server. An admin enters them under Security. Each listener
  selects **Connect**, opens the approval link, then returns to Trill and
  selects **Finish connecting**.
* **Libre.fm** uses the same approval steps without an application key.
* **ListenBrainz** uses your [user token](https://listenbrainz.org/settings/).
* **Self-hosted** uses the [ListenBrainz submission API](https://listenbrainz.readthedocs.io/en/latest/users/api/core.html).
  The admin sets the base URL. For [Maloja](https://github.com/krateng/maloja/blob/master/API.md),
  use `https://your-server.example/apis/listenbrainz`. Trill appends
  `/1/submit-listens`. For a private address, list the numeric IP and port
  in `network.private_media` in `trill.toml` and restart Trill. Each listener
  enters their own server token or API key. Trill checks it on the first play.
  Use HTTPS where possible. HTTP sends the token in plain text.
* **stats.fm** doesn't publish a submission API for Trill plays.

### Which plays count?

Trill uses the person who started playback, or the player's usual or last
listener when nobody signs in. If Trill can't identify a listener, it skips
the play. Audiobooks, podcasts and radio stay out of your music history.

Trill sends the artist, title, album, duration and start time for library
songs longer than 30 seconds. Listen to half the song or four minutes,
whichever comes first. A synced group counts once for its listener.
OpenSubsonic apps can also report plays for their assigned listener.
Avoid enabling the same service in both the app and Trill, or you may get
duplicate plays.

### Manage your connections

Open Preferences to see when Trill last sent a play, how many plays are
waiting and any error from the last attempt. If a token has expired,
disconnect that service and connect again with a new token.

Trill retries temporary failures. **Pause** keeps your connection.
**Disconnect** removes it. Either clears your unsent plays for that service.
Turning a service off in Security clears unsent plays for everyone but keeps
their connections. Changing the self-hosted server or Last.fm application
disconnects everyone from that service.

Trill encrypts tokens and the Last.fm shared secret. Keep a secure copy of
`trill.scrobble.key` from the data directory separately from database backups
to restore connections.

## Bedtime

* **Show the bedtime reminder from**: when the bedtime book banner appears
  (7 pm for children and 9 pm for everyone else, unless you change it). It's
  a slim strip across the top of Music and Audiobooks, with a button on the
  right to start or extend your bedtime book, and it stays until morning.
* **Audiobooks become bedtime stories**: from this time until 6 am, playing a
  book starts a [bedtime story](/docs/books/#bedtime-story). Choose **Only
  when I choose Bedtime story** to play books normally in the evening.
* **Go back** and **Then play for**: how much of last time a bedtime story
  replays (20 minutes unless you change it), and how long it then plays
  (100 minutes).

These follow the person listening: the one who started the story, or the
player's **Usually listened to by** person when it starts from the player
itself.

## This app

* **Theme**: light, dark, or the same as the device.
* **Open at**: Music, Audiobooks, Radio or Now playing.
* **Player to control**: the player Trill picks when it opens, rather than
  the last one used on that device.

Settings marked **Coming soon** (a volume limit and fading in) are shown so
you can see what's planned. They can't be changed yet.

There's no sleep timer setting: set one from the moon button under the queue
when you need it.
