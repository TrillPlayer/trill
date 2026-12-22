---
title: Home Assistant
description: Choose playback, remote control or a dashboard lyric display.
---

## Control existing speakers

Connect the [Squeezebox integration](https://www.home-assistant.io/integrations/squeezebox/)
to Trill on port 9000. Each player appears as a media player.

### Announcements

Trill can [make announcements itself](/docs/announcements/), mixed over the music,
using the same Piper server as Home Assistant. Messages sent from Home
Assistant replace what's playing.

Trill doesn't fetch audio from private addresses unless you allow them, so
text-to-speech announcements from Home Assistant are silent at first. Add
its IP address and port under `[network]` in `trill.toml`, then restart Trill:

```toml
private_media = ["192.168.1.10:8123"]
```

Use the address in Home Assistant's local network URL. Anyone who can start
playback can then make Trill send GET requests to Home Assistant, but without
your Home Assistant login.

## Play through the HAOS machine

Add [Trill apps](https://github.com/TrillPlayer/home-assistant-apps) to the
Home Assistant app store. Install **Trill Player**, name the player, choose
an audio output and start it. Leave the server blank to discover it on the LAN.
To switch an amplifier with the player, set **Power switch** to its Home
Assistant entity (such as `switch.amplifier`): it turns on and off as you
switch the player on and off in Trill.

## Follow lyrics

[Songboard](https://github.com/TrillPlayer/ha-songboard) works independently
of the player app. Use its integration for remote dashboards or the standalone
JavaScript card when the browser can reach Trill. For direct mode use a
trusted dashboard origin and HTTPS if the dashboard uses HTTPS.
