---
title: Android phones
description: Install the universal Android build and choose where to listen.
---

Download the debug APK from [Releases](https://github.com/TrillPlayer/trill/releases)
on an Android 9 or newer ARM phone. Allow installation from your download app
for this install only. The same APK works on [Android TV](/docs/tv/).

Open **Trill** on the same Wi-Fi as the server. Choose the discovered server
or enter its address, for example `192.168.1.10:9000`. Select the phone in the
player picker to hear music locally. Selecting the kitchen instead turns the
phone into a remote for that room.
While Trill is open, the phone's volume buttons change that
room's volume and briefly show Trill's volume slider.

![Phone showing track progress, artwork and transport controls](../../assets/phone.webp)

## Before updating

Tagged builds after v0.1.3 share a dedicated test signing key. Install
updates over the previous build to keep local data. Earlier builds and
locally built APKs may use different keys. If Android refuses the update,
sync progress before uninstalling. Uninstalling clears pairing and downloads.

## Downloads

Use **Download** on an album or book page to keep it on the phone. When the
phone plays something it has downloaded, it plays its own copy instead of
streaming it, whether you're at home or away, and checks in with Trill only
every five seconds. The track carries on if the connection drops. When the
phone is synced with other rooms, Trill streams to it as usual so the rooms
stay together.
