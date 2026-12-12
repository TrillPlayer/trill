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

![Phone showing track progress, artwork and transport controls](../../assets/phone.webp)

## Before updating

Each hosted debug build uses a temporary signing key. Android may reject an
update over an existing install signed with a different key. Test on a spare
device or emulator. Uninstalling removes local data, pairing and downloads.
