---
title: One queue or several?
description: Add a Linux player, select a room and synchronise playback.
---

A player is a destination for sound. The browser controlling it can be on a
different machine. Start by playing an album in one room, then use the player
picker to group a second room with the one already playing. Adjust each
speaker's level separately. Ungroup a room to give it its own queue again.

Switch a grouped room off and on again, or let it lose its connection, and
it picks up at the group's place in the track within a few seconds, without
interrupting the other rooms.

![Artist page showing the available albums](../../assets/artist.webp)

## Use desktop speakers

On the machine with speakers, install the player package and run it in
your normal graphical session. It uses PulseAudio or PipeWire's Pulse service.

```sh
sudo apt install ./trill-player_0.1.4_$(dpkg --print-architecture).deb
trill-player --name Study --pulse
```

Discovery searches the LAN. Pass `--server 192.168.1.10:3483` before
`--pulse` for a specific server. If two systems answer, pin the one you want.

## Players that have gone away

Players that stop connecting, such as an old browser or a speaker you gave
away, are forgotten after 30 days so they leave the players list. A player
you customised in Trill, by naming it, choosing its usual listener, grouping
it or giving it its own favourites, is kept for 180 days. A player with
parental controls is never forgotten automatically, so a child's player can't
come back without its restrictions. A forgotten player that reconnects starts
with fresh settings; its audiobook places are kept. Change the periods in the
`[players]` section of `trill.toml`.
