# Trill for Android TV

A native remote-first player for ARMv7 and ARM64 Android TV devices running
Android 9 or later. The top row holds the playback controls, then Queue,
Browse, Search and Settings. The right-hand pane follows the focused control:
timed lyrics (when Trill has them) for the playback controls, otherwise that
control's pane. Press Down to move into a pane and Back to return to Play/Pause
and the lyrics; in a Browse sub-menu it goes up a level first. Browse mirrors the menus Trill gives Squeezebox players (My Music,
Audiobooks, Favorites and everything below them), starting in My Music. Voice search uses the TV's installed speech recognizer, with a
keyboard option in the same pane. The lava lamp left of the playback controls turns on MilkDrop
visualisations of what the TV is playing, behind the player; it fades away
after ten seconds without a key press, leaving a compact track card and, when available,
four fixed-size lyric rows that slide up as the current lyric changes, highlighted in gold. Press a direction key to bring the controls back. Press Rewind or Fast Forward to
skip tracks. Hold either button to scrub within seekable audio, then release
it to seek to the displayed time.

Connect to a local Trill server, then either use it without signing in or
choose an adult listener. Without signing in, Trill treats the TV app as the
TV player's own controls: give the TV player a parental rule set in Trill's
settings and Browse, Search, radio and DJ Mode follow it (explicit music, book
ages and the rest), and the app can only control players using that rule
set. Settings shows which rule set applies. Signed in, Browse and Search
still use the TV player's rules, since they ask on its behalf. Choose a
discovered server or enter a home IP address or hostname. A bare address
uses HTTP on port 9000. Use HTTP only on a trusted network, or enter the full
`https://` address if available. Once connected, the TV appears in the player list and can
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

Follow [the Android build instructions](../android/README.md). The Android
Gradle project includes the TV sources and resources directly. The TV
wrapper forwards to that project. The phone and TV use the same signed APK.
For household updates follow the [signed update procedure](../android/AGENTS.md#updating-olis-phone-or-tv).
The old com.trillplayer.tv app is separate and its pairing data stays with it.

## Visualisations

[projectM 4.1.8](https://github.com/projectM-visualizer/projectm) uses
LGPL-2.1 and ships as a separate shared library with its modified source.
The beat sensitivity patch in milkdrop/ lets Trill reduce flashing.
The default app includes three original presets. To use a local collection
for which you have rights, set `-PtrillPresets=/absolute/path` on the Gradle
command. The old third-party preset pack has no clear redistribution grant.
