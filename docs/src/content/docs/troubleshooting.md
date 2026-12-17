---
title: Troubleshooting
description: Check the server, network and audio output in order.
---

## The server is missing

Open its web address from the controller. If that works, try the server IP
instead of LAN discovery. Discovery broadcasts usually stay on one subnet.

| Port | Use |
| --- | --- |
| 9000 TCP | Browser, audio streams and control API |
| 3483 UDP | LAN discovery |
| 3483 TCP | Player connection |
| 9090 TCP | Legacy control interface |

Keep these ports private. A working web page alone does not confirm that the
player port is reachable.

## Playback is silent

Check the selected player, its mute state and the output device. On Linux,
`pactl list short sinks` lists output names. If only browser playback fails,
check `lame --version` (browser playback encodes MP3 with LAME) and the
server's media isolation messages.

## A room drops out or sounds out of sync

Open **Settings → Devices** and select the connected player's name. Under
**Playback diagnostics**, choose one, five or ten minutes. Move the pointer
over the graph to compare readings at the time you heard the problem.

- If the buffer ran down, check whether throughput fell or latency rose
  just beforehand. Try the same track on a wired connection.
- In a group, positive **Sync drift** means the room is ahead of the
  reference player. Negative means it's behind. The reference itself
  shows the difference from the room furthest out of sync.
- A gap means a reading is missing. Some players report only part of
  this information.

The details above the graph show the audio format and whether Trill is
converting it. If only one album skips, compare it with a track that plays
cleanly on the same player.

## The library is empty

Check the path and permissions as the account running Trill. In Docker,
check the path inside the container. Confirm that the server configuration
points to the same mount. Avoid changing ownership across a shared library.
