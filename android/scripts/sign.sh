#!/bin/bash
# Sign an APK, or an app bundle for Google Play, with the Trill key.
set -euo pipefail
umask 077
src=${1:?input APK or AAB}
dest=${2:?output file}
tools="$ANDROID_HOME/build-tools/36.0.0"
key=$(mktemp "${RUNNER_TEMP:-/tmp}/trill-key.XXXXXXXX")
trap 'rm -f -- "$key"' EXIT
printf '%s' "${TRILL_DEBUG_KEYSTORE_B64:?Missing Trill signing secret}" | base64 --decode > "$key"
unset TRILL_DEBUG_KEYSTORE_B64
export TRILL_KEYSTORE_PASSWORD="${TRILL_KEYSTORE_PASSWORD:-android}"
expected=31ab2cf23cba187116f6e03019c9481bce61fae8949b3ab4e86dbe1b51d1c809
if [[ $src == *.aab ]]; then
    jarsigner -keystore "$key" -storepass:env TRILL_KEYSTORE_PASSWORD -keypass:env TRILL_KEYSTORE_PASSWORD \
        -sigalg SHA256withRSA -digestalg SHA-256 -signedjar "$dest" "$src" androiddebugkey >/dev/null
    keytool -printcert -jarfile "$dest" | tr -d ': \t' | grep -Fix "SHA256$expected"
    exit
fi
# F-Droid copies this signature onto its own build, so signing must not move
# anything inside the APK.
"$tools/apksigner" sign --ks "$key" --ks-key-alias androiddebugkey \
    --ks-pass env:TRILL_KEYSTORE_PASSWORD --key-pass env:TRILL_KEYSTORE_PASSWORD \
    --alignment-preserved true --v4-signing-enabled false --out "$dest" "$src"
"$tools/apksigner" verify --print-certs "$dest" | grep -Fx "Signer #1 certificate SHA-256 digest: $expected"
