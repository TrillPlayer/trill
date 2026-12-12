---
title: Home Assistant
description: Choose playback, remote control or a dashboard lyric display.
---

## Control existing speakers

Connect the [Squeezebox integration](https://www.home-assistant.io/integrations/squeezebox/)
to Trill on port 9000. Each player appears as a media player.

## Play through the HAOS machine

Add [Trill apps](https://github.com/TrillPlayer/home-assistant-apps) to the
Home Assistant app store. Install **Trill Player**, name the room, choose
an audio output and start it. Leave the server blank to discover it on the LAN.

## Follow lyrics

[Songboard](https://github.com/TrillPlayer/ha-songboard) works independently
of the player app. Use its integration for remote dashboards or the standalone
JavaScript card when the browser can reach Trill. For direct mode use a
trusted dashboard origin and HTTPS if the dashboard uses HTTPS.
