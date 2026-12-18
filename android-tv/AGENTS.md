# Trill Android TV

This is a native, remote-first interface for ARMv7 Android TV. Keep D-pad
focus distinct from playback state. Keep transport controls usable with
both a remote and the Android media session. Keep the build timestamp in Settings.

The TV and phone share one APK. For build checks, the TV Gradle wrapper
forwards to `android/`. **Never install the raw Gradle APK on the user’s TV.**
Follow [the signed update procedure](../android/AGENTS.md#updating-the-users-phone-or-tv).
Preserve both the current app and any legacy `com.trillplayer.tv` installation.
Leave interactive testing to the user unless they explicitly request it.
