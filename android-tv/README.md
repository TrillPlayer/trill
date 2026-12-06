# Trill for Android TV

A native remote-first player for 32-bit ARM Android TV devices running
Android 9 or later. The top row holds the playback controls, then Queue,
Browse, Search and Settings. The right-hand pane follows the focused control:
timed lyrics (when Trill has them) for the playback controls, otherwise that
control's pane. Press Down to move into a pane and Back to return to Play/Pause
and the lyrics; in a Browse sub-menu it goes up a level first. Browse mirrors the menus Trill gives Squeezebox players (My Music,
Audiobooks, Favorites and everything below them), starting in My Music. Voice search uses the TV's installed speech recognizer, with a
keyboard option in the same pane. Press Rewind or Fast Forward to
skip tracks. Hold either button to scrub within seekable audio, then release
it to seek to the displayed time.

Connect to a local Trill server and choose an adult listener. The debug
APK accepts a home IP address or hostname and defaults to port 9000
when you omit it. Once signed in, the TV appears in the player list and can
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
