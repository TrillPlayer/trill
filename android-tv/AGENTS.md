# Trill Android TV

This is a native, remote-first interface for ARMv7 Android TV. Keep D-pad
focus distinct from playback state. Keep transport controls usable with
both a remote and the Android media session. Keep the build timestamp in Settings.

The TV and phone share one APK. For build checks, the TV Gradle wrapper
forwards to `android/`. **Never install the raw Gradle APK on Oli’s TV.**
Follow [the signed update procedure](../android/AGENTS.md#updating-olis-phone-or-tv).
Preserve both the current app and any legacy `com.trillplayer.tv` installation.
Oli handles interactive testing unless explicitly requested.
