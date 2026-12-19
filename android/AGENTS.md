# Trill Android

The WebView uses the shared Trill UI. Keep native hooks, media notifications,
download storage, and network selection in the Android app. Match the shared
Trill visual styles. Preserve the app ID and existing pairing data on updates.

For shared UI-only edits, follow [the web checks](../web/AGENTS.md).
For native code, resources, packaging or build configuration changes, run
`./gradlew --offline :app:assembleDebug` in `android/` as a build check.

## Updating the user's phone or TV

**Never install `app-debug.apk` directly or run `installDebug`.** Gradle uses
the developer’s debug key. Both devices use the universal ARM64/ARMv7
`com.trillplayer.android` APK signed with the Trill test key. The phone
bundles the web UI, so a server deploy alone cannot update that copy.

For an authorised phone update, run this from the repository root. A
request to push to the phone is enough. Discover the current port each
time, even when no port was supplied.

```bash
android/scripts/push.sh phone
```

The script reads `TRILL_PHONE_SERIAL` from the ignored `.env.android`. This
is the paired phone's stable `adb shell getprop ro.serialno`. Keep that
value local. The script looks up the Android wireless debugging connect
service using Avahi or ADB mDNS, then verifies the connected phone's
identity. A matching USB or existing ADB connection also works. Use
`android/scripts/push.sh --check phone` for discovery and certificate
verification alone. If discovery fails, check wireless debugging and
pairing. Never guess a port or substitute another device.

For the TV, confirm the intended device with `adb devices -l` and connect
to its current address if needed. Run `android/scripts/push.sh --serial
"$serial"` with its exact ADB serial. Only target authorised devices.

The script checks the installed package and pinned signing certificate
before building offline. It signs a separate APK with
`android/scripts/sign-debug.sh`, verifies the signer again and installs
that file with `adb install -r`. It checks for ADB success and a changed
update time. Keep shell tracing off. Never print, commit or copy the
signing key into the repo. Leave UI testing to the user.

**Stop on a missing key, missing package, fingerprint mismatch or
`INSTALL_FAILED_UPDATE_INCOMPATIBLE`.** Check the device, package and signing
key. Report the mismatch if unresolved. Never uninstall, clear app data,
regenerate keys or change the pinned fingerprint to force an update.
