---
title: Android TV
description: Open the TV interface and use the remote to control playback.
---

Install the same ARM APK as on the [phone](/docs/android/). The TV launcher
opens the remote-friendly interface. The former separate TV package can
remain installed, but its settings do not transfer to the new app.

Connect to Trill on the local network. Select **Browse**, press Down to enter
the panel, then select an album. Back moves up one level. Return focus to the
playback controls to follow timed lyrics when available.

![TV playback with the current lyric highlighted](../../assets/tv.webp)

If music trails other speakers, try **Settings → Speaker delay compensation**.
Use **Settings → Audio output** to check the HDMI route. The lava lamp opens
the visualiser. The distributed build includes three Trill presets.

## Start from Chromecast

This needs the version of the app with Google Cast, not the `foss` one. On a
supported Android TV, pair the Trill app with your server first.
Then choose the TV's Chromecast entry in Trill and play an album. When
the TV app identifies itself, the queue moves to its usual Trill player.
Trill remembers the link for next time. If the app is unavailable, the
server tries the web receiver and then the standard Google Cast receiver.
