# Trill for Android

Trill for Android plays a Trill library at home and keeps selected music
and audiobooks on the phone for offline listening. At home the native
libtrill player can join compatible Squeezebox and Trill sync groups. The
app can also control another room while showing its media controls.

The phone and Android TV now share one application ID, `com.trillplayer.android`.
Use CMake, Ninja, Git, Python 3.11+, the pinned projectM checkout and both Rust targets.
Initialise the player submodule at the Trill root first. See [native notices](NOTICES.md).
The TV launcher opens the native D-pad interface.

## Requirements

- Android 9 or newer on an ARM64 or ARMv7 phone or TV.
- JDK 21, Android SDK platform 37 and Android NDK r27c.
- Rust with both Android ARM targets and a Linux x86-64 build host.

Set `JAVA_HOME`, `ANDROID_HOME` and `ANDROID_NDK_HOME` to the respective
installations. The NDK can also live in `.tooling/android-ndk-r27c`.

```sh
rustup target add aarch64-linux-android armv7-linux-androideabi
./scripts/prepare-projectm.sh
./gradlew :app:assembleDebug
```

The app ID is `com.trillplayer.android`. Gradle signs
`app/build/outputs/apk/debug/app-debug.apk` with your local debug key.
Use that APK only for your own development installs signed with that key.
Updating a Trill test release requires the matching Trill signature.
For household devices, follow the [signed update procedure](AGENTS.md#updating-the-users-phone-or-tv).
Run `android/scripts/push.sh phone` from the repository root to discover
the paired phone and install an update. Use `--check phone` to verify the
connection and installed certificate without building or installing.

Both debug and release builds discover servers on local Wi-Fi and Ethernet.
Use HTTP only on a trusted network. Anyone who can intercept the connection
can read PINs, session cookies and pairing credentials. If your server supports
HTTPS, enter its full `https://` address.
Gradle packages the shared Trill browser UI, artwork, and playback engine
alongside the Android-specific networking, media and downloads code.

## Listen and download

Open Trill on your home network, select the discovered server or enter its
address, and choose a listener. A bare address uses HTTP on port 9000.
Select **This phone** to listen locally, or use the player menu to
join an existing room. Local listening uses Android media volume.

Use **Download** on an album or book page. Open **Downloads** in the player
menu for offline playback and the option to keep the current audiobook
downloaded. Progress reconciles when the phone reconnects. Away from the
server, the library shows downloaded media.

When **This phone** plays something it has downloaded, it plays its own copy
instead of streaming it, at home or through the relay. Trill still runs the
queue and the controls, but nothing is streamed, the phone reports only every
five seconds, and the track keeps playing if the connection drops. Trill
streams as usual when the phone is synced with other players, when the
player's sound settings (speech softening, balance) need processing, or when
the download is older than the file on the server.

A VPN route to the server needs TCP 9000 for app requests and TCP 3483 for
live playback. Trill also needs to allow the address it sees from the VPN.
Discovery uses the LAN.

## Development

`scripts/test-server.py /path/to/trill` tests the server endpoints for
downloads with a temporary audiobook library. Use `./gradlew :app:lintDebug`
for Android lint.

[Trill Server](../README.md) ·
[Trill for Android TV](../android-tv/README.md)
