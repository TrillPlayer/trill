---
title: Announcements
description: Say something, or play a silly sound, on your players over the music.
---

The walkie-talkie button at the top of Trill sends a message to one player,
several or all of them. Choose who hears it from the menu at the top right.
**This device** plays it where you are as well, or by itself to hear it first.

- **To talk**, hold the round button, speak and let go. The dots around it light
  up with your voice, and the ring fills as the time runs out. The message is sent as
  you let go. To throw it away, drag to the bin before letting go. A quick tap
  sends nothing, and neither does a recording that's interrupted.
- **To type**, write the message on the display and press Enter or choose
  **Send**. **Listen** plays it on the device you're holding first.

## Soundboard

The soundboard is in the same window. Press a sound to play it on the players
you've chosen. It plays over the music just as a message does. Press
another and it cuts off the first straight away. A message does too, but a
sound never cuts off a message.

[Trill's own player](/docs/home-assistant/) plays sounds the moment you press them,
over whatever is on, including audiobooks. Squeezeboxes and squeezelite play the
next one about a quarter of a second after you press it, without a gap. Cast
speakers and the phone and TV apps pause briefly between sounds.

To hear sounds yourself first, choose only **This device** in the menu.

Trill comes with no sounds: each server has its own. Put audio files in the
`soundboard` folder of Trill's data directory
(`~/.local/share/trill/soundboard` unless you've moved it), with a folder for
each group:

```text
soundboard/
  Horns/
    Air horn.mp3
    Sad trombone.mp3
  Animals/
    Quack.wav
```

Each button is named after its file. Trill plays MP3, M4A, Ogg, Opus, FLAC and
WAV files of up to 30 seconds and 6 MB, and evens out their loudness. Open the
window again to see new files; there's no need to restart Trill. Automatic
backups cover the database only, so keep your own copy of the sounds.

## Sending and retrying

The window stays open for the next message, and a note says who the last one
went to. If one can't be sent, choose **Retry**, or **Send** again for typed
messages.

With a keyboard, hold Space or Enter to talk and press Escape to discard.
With a screen reader, press the button once to start and again to send.
Recordings can last up to 30 seconds, and typed messages can be up to 500
characters.

## What happens to what's playing

- **Music and live radio** fade out for a moment, play on quietly
  under the message, then come back up. The queue doesn't change.
- **Audiobooks and podcasts** pause, then carry on from the same place.
- **Players that are doing nothing** play the message and stop.
- **Players that are off** switch on for it and off again, if you chose them
  by name. **All that are on** leaves them alone.
- **Players away from home**, such as your phone on remote access, play a
  message only if you choose them by name. The list says which are away, and
  **All that are on** leaves them out unless they're grouped with a
  player at home. A phone playing a downloaded song streams the rest of that
  song from Trill, at about the same data rate as other music away from home.

Players in a group play the same thing, so a message to one is heard on all.
Several messages play one after another.

Chromecast and AirPlay speakers take longer to change over, and music on
them stops without fading first. Their volume isn't changed.

## Who can use it

Announcements need a signed-in person. They work at home and through remote
access. An app that's only linked to someone by its address can't send them.

Adults and admins can announce. Children can't unless an admin edits them
under **Settings → Security** and turns on **Can make announcements**. Turn it
off there to stop an adult.

Trill leaves out players with a bedtime book or a sleep timer running, and
says so. An adult can choose **Announce anyway**. Only an admin can announce
on a player during its off-times.

Trill notes in **Activity** who announced and where, but not what they said. For
a sound, it notes which one, for the first 20 in a minute.
Recordings are kept in memory and dropped once the song they played over has
finished.

## Talking needs HTTPS

Browsers only allow the microphone on a secure page. Open Trill at an
`https://` address to talk, or use the Android app, which asks for the
microphone the first time. Typed messages work either way.

## Set up typed messages

Trill speaks through [Piper](https://github.com/rhasspy/wyoming-piper), the
same speech server Home Assistant uses. In **Settings → Announcements**, enter
its address and port (usually 10200) and choose **Check**. Then pick a voice,
try it with **Listen here** and save.

**Speaking speed** sets how fast messages are spoken, whichever voice you
choose. Trill times the voice and slows it down or speeds it up without
changing its pitch. Normal is about 155 words a minute. Recordings always play
as you said them.

Voices marked as downloads are fetched by Piper the first time they're used,
which can take a while. The settings are also in `trill.toml`:

```toml
[announce]
piper = "192.168.1.10:10200"
voice = "en_GB-alba-medium"
speed = 155
```

## How loud messages are

Trill makes every message and sound about as loud as a loud record, and turns
the player up for it, about twice as loud as you're listening. The player goes
back down afterwards, in a moment of silence before the music returns. It never
goes past a parental volume limit. Muted players, and players turned all the
way down, stay silent.

To change this for a player, open it under **Settings → Devices** and set
**Announcement volume**. **Same as the player** leaves its volume alone.
**At least 60%**, for example, turns up a player that's below that and leaves a
louder one as it is.

Trill can't turn up Chromecast and AirPlay speakers, or players that set their
own volume.
