# Trill Android

The WebView uses the shared Trill UI. Keep native hooks, media notifications,
download storage, and network selection in the Android app. Match the shared
Trill visual styles. Google Play services may only be used in the `play`
sources, with a matching stub in `foss`. Preserve the app ID and existing pairing data on updates.

For shared UI-only edits, follow [the web checks](../web/AGENTS.md).
For native code, resources, packaging or build configuration changes, run
`./gradlew --offline :app:assemblePlayDebug :app:compileFossDebugKotlin` in `android/` as a build check.

## Updating the user's phone or TV

**Never install `app-play-debug.apk` directly or run `installPlayDebug`.** Gradle uses
the developer’s debug key. Both devices use the universal ARM64/ARMv7
`com.trillplayer.android` APK signed with the Trill key. The phone
bundles the web UI, so a server deploy alone cannot update that copy.

For an authorised phone update, run this from the repository root. A
request to push to the phone is enough. Discover the current port each
time, even when no port was supplied.

```bash
android/scripts/push.sh phone
```

The script reads `TRILL_PHONE_SERIAL` from the ignored `.env.android`. This
is the paired phone's stable `adb shell getprop ro.serialno`. Keep that
value local. The script finds the phone's current wireless debugging port
by itself, in this order: an existing USB or ADB connection, the last good
address in `~/.cache/trill/phone-adb`, the `_adb-tls-connect._tcp` service
via Avahi or ADB mDNS, then an nmap scan of ports 30000–49999 on the
phone's IP (`TRILL_PHONE_IP`, else the cached IP, else `10.10.0.200`).
Every candidate must report the configured serial before it is used, and
the script prints which address and method it chose. Use
`android/scripts/push.sh --check phone` for discovery and certificate
verification alone. If it reports nothing found, ask the user to turn on
Wireless debugging or plug in USB. Never substitute another device.

For the TV, confirm the intended device with `adb devices -l` and connect
to its current address if needed. Run `android/scripts/push.sh --serial
"$serial"` with its exact ADB serial. Only target authorised devices.

The script checks the installed package and pinned signing certificate
before building offline. It signs a separate APK with
`android/scripts/sign.sh`, verifies the signer again and installs
that file with `adb install -r`. It checks for ADB success and a changed
update time. Keep shell tracing off. Never print, commit or copy the
signing key into the repo. Leave UI testing to the user.

**Stop on a missing key, missing package, fingerprint mismatch or
`INSTALL_FAILED_UPDATE_INCOMPATIBLE`.** Check the device, package and signing
key. Report the mismatch if unresolved. Never uninstall, clear app data,
regenerate keys or change the pinned fingerprint to force an update.
