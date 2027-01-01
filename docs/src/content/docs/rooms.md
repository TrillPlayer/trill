---
title: One queue or several?
description: Set up multi-room audio across speakers, phones and portable players.
---

A player is a destination for sound: speakers that stay in one room, or
something you carry around, such as a phone or a Squeezebox Radio on its
battery. The browser controlling it can be on a different machine.

For multi-room audio, group players so they play the same queue in time with
each other. Start by playing an album on one player, then use the player
picker to group a second one with the one already playing. Adjust each
speaker's level separately. Ungroup a player to give it its own queue again.

Switch a grouped player off and on again, or let it lose its connection, and
it picks up at the group's place in the track within a few seconds, without
interrupting the other players.

![The players list, with the kitchen and study playing together](../../assets/players.webp)

## Use desktop speakers

On the machine with speakers, install the player package and run it in
your normal graphical session. It uses PulseAudio or PipeWire's Pulse service.

```sh
sudo apt install ./trill-player_0.1.7_$(dpkg --print-architecture).deb
trill-player --name Study --pulse
```

Discovery searches the LAN. Pass `--server 192.168.1.10:3483` before
`--pulse` for a specific server. If two systems answer, pin the one you want.

## Players that are switched off

A player you've customised, such as a child's Radio, stays in **Settings →
Devices** while it's off, with when it was last seen. Any other player stays
for two weeks after it was last connected, and **Show older players** lists the
rest. Choose a player's name to change its settings: they apply when it comes
back. An admin can open **Activity** from there to see what it has been doing.
The Activity page names every player in the log, whether or not it's connected.
Its player filter leaves out players that connected but never did anything.

## Players that have gone away

Players that stop connecting, such as an old browser or a speaker you gave
away, are forgotten after 30 days so they leave the players list. A player
you customised in Trill, by naming it, choosing its usual listener, grouping
it or giving it its own favourites, is kept for 180 days. A player with
parental controls is never forgotten automatically, so a child's player can't
come back without its restrictions. A forgotten player that reconnects starts
with fresh settings; its audiobook places are kept. Change the periods in the
`[players]` section of `trill.toml`. To forget a disconnected player straight
away, open its settings and choose **Forget this player**.

## Share Android phone audio

On Android 10 or later, sign in to Trill as a household adult on your home
network. Open the player picker, tap **Share phone audio** and choose a player
or group. Approve Android's audio recording and screen sharing prompts.
Trill sends playback audio only. It doesn't capture the screen or microphone.

Start playing in another app within 45 seconds. Some apps block capture.
The player keeps playing its current selection until it receives audio.
The phone may also play sound locally.

Use **Stop sharing** in the notification or player picker, or press Stop
on the receiving player. Sharing also ends after a minute of silence. Press
Play on that player to return to its previous queue.

This works without advertising a public receiver. Trill excludes groups
that include the sending phone, players where casting was explicitly turned
off, and players blocked by listening rules, baby mode or bedtime stories.

## AirPlay, AriaCast and Chromecast

An admin can manage casting under **Settings → Devices**. Trill discovers
Chromecast speakers by default. AirPlay and AriaCast are experimental
and off by default. The player table shows which players allow incoming
audio.

### Play phone audio through AirPlay or AriaCast

1. Select the player’s name and turn on **Enable casting**. Trill advertises
   the connected player under its existing name on AirPlay and AriaCast.
   Changes take effect within a few seconds.
2. Connect the phone to the same network. On an iPhone
   or iPad, play something and select the destination in Control Centre's
   AirPlay picker. On Android, use **Send** in the
   [AriaCast app](https://github.com/AriaCast/AriaCast-app). Android apps
   can prevent audio capture.
3. Control the programme on the phone. Use Trill for the player's volume. Disconnect
   on the phone or stop playback in Trill to end the session. Press Play in
   Trill to return to the player's queue.

Only advertise players on a trusted network. There is no Trill sign-in for
incoming audio. Anyone with network access to a receiver can interrupt a
player and turn it on. A grouped destination plays on the active members of
its current group. Every member must allow casting. Trill refuses the
session if any member has a parental profile, baby mode, a blocking timer
or an active bedtime story. End casting before regrouping. The phone can
briefly list disconnected players and can still list blocked ones.

### Use a network speaker

Under **Discovery** below the player table, select the type of speaker
you own and save. For AriaCast, enable **Receive** on the other device.
After restarting Trill, choose the speaker in the player picker and start
a track. The speaker must be discoverable over local IPv4 multicast DNS.
New player approval still applies.

Choose **Chromecast** to play from Trill on Google Cast devices. To send
phone audio to one of those speakers through Trill, open its player settings
and enable casting, then use AirPlay or AriaCast. Trill players do not appear
as Google Cast receivers.

On supported Android TVs, pair the Trill app with the same server first.
Start playback on the TV’s Chromecast entry. Once the app identifies its
player, Trill moves the queue to that player and remembers the link. The TV
then uses SlimProto for audio and keeps its native player name and settings.
If the app is unavailable, Trill tries its web receiver and then the standard
Google Cast receiver.

AirPlay output supports classic RAOP and AirPlay 2 receivers that accept
temporary pairing. Receivers requiring a PIN, a password or an Apple Home
invitation are unsupported. These speakers play individually. Expect a
delay when starting or changing tracks. Gapless playback, video and
synchronisation with other players are unavailable on these outputs.
