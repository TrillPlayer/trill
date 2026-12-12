---
title: One queue or several?
description: Add a Linux player, select a room and synchronise playback.
---

A player is a destination for sound. The browser controlling it can be on a
different machine. Start by playing an album in one room, then use the player
picker to group a second room with the one already playing. Adjust each
speaker's level separately. Ungroup a room to give it its own queue again.

![Artist page showing the available albums](../../assets/artist.webp)

## Use desktop speakers

On the machine with speakers, install the player package and run it in
your normal graphical session. It uses PulseAudio or PipeWire's Pulse service.

```sh
sudo apt install ./trill-player_0.1.3_$(dpkg --print-architecture).deb
trill-player --name Study --pulse
```

Discovery searches the LAN. Pass `--server 192.168.1.10:3483` before
`--pulse` for a specific server. If two systems answer, pin the one you want.
