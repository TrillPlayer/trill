# Trill for Android TV

A native remote-first player for 32-bit ARM Android TV devices running
Android 9 or later. The top row holds the playback controls, then Queue,
Browse, Search and Settings. The right-hand pane follows the focused control:
timed lyrics (when Trill has them) for the playback controls, otherwise that
control's pane. Press Down to move into a pane and Back to return to Play/Pause
and the lyrics; in a Browse sub-menu it goes up a level first. Browse mirrors the menus Trill gives Squeezebox players (My Music,
Audiobooks, Favorites and everything below them), starting in My Music. Voice search uses the TV's installed speech recognizer, with a
keyboard option in the same pane. The lava lamp left of the playback controls turns on MilkDrop
visualisations of what the TV is playing, behind the player; it fades away
after ten seconds without a key press, and any key brings it back. Press Rewind or Fast Forward to
skip tracks. Hold either button to scrub within seekable audio, then release
it to seek to the displayed time.

Connect to a local Trill server, then either use it without signing in or
choose an adult listener. Without signing in, Trill treats the TV app as the
TV player's own controls: give the TV player a parental rule set in Trill's
settings and Browse, Search, radio and DJ Mode follow it (explicit music, book
ages and the rest), and the app can only control players using that rule
set. Settings shows which rule set applies. Signed in, Browse and Search
still use the TV player's rules, since they ask on its behalf. The debug
APK accepts a home IP address or hostname and defaults to port 9000
when you omit it. Once connected, the TV appears in the player list and can
join sync groups under its device name with a `Trill TV` suffix.

**Settings → Audio output** shows the current route, HDMI formats Android reports for
direct output, and available Android decoders. Reports depend on the TV,
its HDMI settings and the connected equipment. The libtrill player uses
stereo PCM up to 48 kHz for playback and synchronization. [Android audio
routing reference](https://developer.android.com/reference/android/media/AudioManager#getDirectPlaybackSupport(android.media.AudioFormat,%20android.media.AudioAttributes))

Use **Speaker delay compensation** in the same screen when the TV sounds
late next to another player. Increasing the value compensates for time
spent in the TV or receiver after Android's playback timestamp.

## Build

Use JDK 21, Android SDK platform 36, and NDK r27c. Set `ANDROID_HOME` and
`ANDROID_NDK_HOME` for your installation. The TV app uses the same Rust playback engine and server connection as
the phone app. The Gradle build writes its timestamp under **Settings**.

```sh
rustup target add armv7-linux-androideabi
./gradlew :app:assembleDebug
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Open **Trill** from the Android TV launcher.

[Trill Server](../README.md) ·
[Trill for Android](../android/README.md)

## MilkDrop visualisations

The visualiser is [projectM](https://github.com/projectM-visualizer/projectm)
v4.1.8 (LGPL-2.1), built from source as its own shared library,
`libprojectM-4.so`, beside Trill's JNI wrapper (`milkdrop/milkdrop.c`). It
plays the [cream of the crop](https://github.com/projectM-visualizer/presets-cream-of-the-crop)
preset pack. The build expects both under `.tooling/`:

```sh
git clone --depth 1 --branch v4.1.8 --recurse-submodules --shallow-submodules \
  https://github.com/projectM-visualizer/projectm.git .tooling/projectm
git clone --depth 1 https://github.com/projectM-visualizer/presets-cream-of-the-crop.git .tooling/presets
```

`scripts/build-milkdrop.sh` applies one change to projectM,
`milkdrop/projectm-beat-sensitivity.patch`, which makes its beat sensitivity
setting scale how far the beat levels swing; the TV uses 0.5, so presets that
flash on every beat are calmer. The script then builds projectM and the
wrapper with the NDK, and
Gradle packs the presets as numbered assets with an index of their names.
It leaves out presets that draw custom shapes more than 300 times a frame,
which the TV can't run smoothly. The app times every other preset once it has
blended in and skips, for good, any that can't hold 18 fps (logged under the
`TrillTv` tag as `MilkDrop <fps> fps: <preset>`).
