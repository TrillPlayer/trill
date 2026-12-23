---
title: Android phones
description: Install the universal Android build and choose where to listen.
---

Download `trill-vX.Y.Z-android.apk` from [Releases](https://github.com/TrillPlayer/trill/releases)
on an Android 9 or newer ARM phone. Allow installation from your download app
for this install only. The same APK works on [Android TV](/docs/tv/).

The `-android-foss.apk` file is the same app without Google's proprietary Cast
library. With it, Chromecast can't open the Trill TV app and plays through
Trill's web receiver instead.

Open **Trill** on the same Wi-Fi as the server. Choose the discovered server
or enter its address, for example `192.168.1.10:9000`. Select the phone in the
player picker to hear music locally. Selecting the kitchen instead turns the
phone into a remote for that player.
While Trill is open, the phone's volume buttons change that
player's volume and briefly show Trill's volume slider.

![Phone showing track progress, artwork and transport controls](../../assets/phone.webp)

## Try it without a server

Choose **Try the demo** on the connect screen. It downloads some free music
and audiobooks (about 9 MB) from trillplayer.com, and everything then stays on
the phone. You can browse, search, listen and download. Radio, settings and
playing to other players need a server. Choose **Leave the demo** in the
player picker to delete it and connect to your own.

## Before updating

Tagged builds after v0.1.3 share one signing key. Install
updates over the previous build to keep local data. Earlier builds and
locally built APKs may use different keys. If Android refuses the update,
sync progress before uninstalling. Uninstalling clears pairing and downloads.

## Downloads

Use **Download** on an album or book page to keep it on the phone. When the
phone plays something it has downloaded, it plays its own copy instead of
streaming it, whether you're at home or away, and checks in with Trill only
every five seconds. The track carries on if the connection drops. When the
phone is synced with other players, Trill streams to it as usual so they
stay together.
