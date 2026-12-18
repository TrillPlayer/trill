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

1. Confirm the intended device with `adb devices -l`. For wireless debugging,
   use the current address and port with `adb connect HOST:PORT`. Set
   `serial` to the exact ADB serial. Never reuse an old wireless port blindly.
2. Run this Bash block from the repository root for each authorised target.
   It checks the installed signer before building, signs a separate file,
   checks both certificates against the project pin and installs in place.
   Keep shell tracing off. Never print, commit or copy the key into the repo.

```bash
(
  set +x
  set -euo pipefail
  : "${serial:?Set serial to the intended adb device first}"
  # Local SDK and signing paths can be set in the ignored .env.android.
  if [[ -f .env.android ]]; then source ./.env.android; fi
  : "${JAVA_HOME:?Set JAVA_HOME}" "${ANDROID_HOME:?Set ANDROID_HOME}"
  export JAVA_HOME ANDROID_HOME
  export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/27.2.12479018}"
  export PATH="$JAVA_HOME/bin:$PATH"
  key="${TRILL_DEBUG_KEYSTORE:-$HOME/.config/trill-android/ci-debug.jks}"
  test -r "$key"
  signer="$ANDROID_HOME/build-tools/36.0.0/apksigner"
  expected=$(sed -n 's/^expected=//p' android/scripts/sign-debug.sh)
  [[ "$expected" =~ ^[0-9a-f]{64}$ ]]
  package=com.trillplayer.android
  work=$(mktemp -d)
  trap 'rm -f -- "$work/installed.apk" "$work/signed.apk"; rmdir "$work"' EXIT
  device=(adb -s "$serial")
  base=$("${device[@]}" shell pm path "$package" | tr -d '\r' | sed -n 's/^package:\(.*\/base\.apk\)$/\1/p')
  test -n "$base"
  "${device[@]}" pull "$base" "$work/installed.apk"
  "$signer" verify --print-certs "$work/installed.apk" |
    grep -Fx "Signer #1 certificate SHA-256 digest: $expected"

  (cd android && ./gradlew --offline :app:assembleDebug)
  TRILL_DEBUG_KEYSTORE_B64="$(base64 -w0 "$key")" \
    bash android/scripts/sign-debug.sh \
      android/app/build/outputs/apk/debug/app-debug.apk "$work/signed.apk"
  "${device[@]}" install -r "$work/signed.apk"
  "${device[@]}" shell dumpsys package "$package" | grep -E 'versionName=|lastUpdateTime='
)
```

3. Confirm ADB reports `Success` and the update time changed. Leave UI
   testing to the user. No screenshots unless requested.

**Stop on a missing key, missing package, fingerprint mismatch or
`INSTALL_FAILED_UPDATE_INCOMPATIBLE`.** Check the device, package and signing
key. Report the mismatch if unresolved. Never uninstall, clear app data,
regenerate keys or change the pinned fingerprint to force an update.
