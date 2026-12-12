#!/bin/bash
# Sign only the test application. No Play signing credentials belong here.
set -euo pipefail
umask 077
src=${1:?input APK}
dest=${2:?output APK}
tools="$ANDROID_HOME/build-tools/36.0.0"
key=$(mktemp "${RUNNER_TEMP:-/tmp}/trill-debug.XXXXXXXX")
trap 'rm -f -- "$key"' EXIT
printf '%s' "${TRILL_DEBUG_KEYSTORE_B64:?Missing Trill debug signing secret}" | base64 --decode > "$key"
unset TRILL_DEBUG_KEYSTORE_B64
"$tools/apksigner" sign --ks "$key" --ks-key-alias androiddebugkey \
    --ks-pass pass:android --key-pass pass:android --v4-signing-enabled false --out "$dest" "$src"
expected=31ab2cf23cba187116f6e03019c9481bce61fae8949b3ab4e86dbe1b51d1c809
"$tools/apksigner" verify --print-certs "$dest" | grep -Fx "Signer #1 certificate SHA-256 digest: $expected"
