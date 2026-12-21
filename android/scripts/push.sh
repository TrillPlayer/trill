#!/usr/bin/env bash
# Update an existing Trill test installation in place. Keep signing secrets out of logs.
set +x
set -euo pipefail
cd "$(dirname "$0")/../.."
if [[ -f .env.android ]]; then source ./.env.android; fi

fail() { printf '%s\n' "$*" >&2; exit 1; }
check=0
if [[ ${1:-} == --check ]]; then check=1; shift; fi

cache="${XDG_CACHE_HOME:-$HOME/.cache}/trill/phone-adb"

# Only use Android's connect service. Its pairing port cannot install updates.
mdns_addresses() {
  local prefix="adb-$TRILL_PHONE_SERIAL-"
  if command -v avahi-browse >/dev/null; then
    timeout 6 avahi-browse -rtp _adb-tls-connect._tcp |
      awk -F';' -v prefix="$prefix" '$1 == "=" && index($4, prefix) == 1 && $5 == "_adb-tls-connect._tcp" {
        if ($8 ~ /^[0-9.]+$/) print $8 ":" $9
        else if ($8 ~ /^[0-9A-Fa-f:]+$/) print "[" $8 "]:" $9
      }' || true
  fi
  adb mdns services | awk -v prefix="$prefix" 'index($1, prefix) == 1 && $2 ~ /^_adb-tls-connect\._tcp\.?$/ {print $3}'
}

# Without multicast, scan the phone's wireless debugging port range. Every
# candidate must still report the configured serial before it is used.
scan_addresses() {
  local ip=${TRILL_PHONE_IP:-}
  [[ -n $ip || ! -r $cache ]] || ip=$(sed -n 's/^\([0-9.]*\):[0-9]*$/\1/p' "$cache")
  ip=${ip:-10.10.0.200}
  [[ $ip =~ ^[0-9.]+$ ]] || return 0
  printf 'Scanning %s for wireless debugging ports\n' "$ip" >&2
  if command -v nmap >/dev/null; then
    timeout 60 nmap -Pn -T4 --open -p 30000-49999 -oG - "$ip" 2>/dev/null |
      grep -o '[0-9]*/open/tcp' | cut -d/ -f1 | sed "s/^/$ip:/" || true
  else
    local port
    for port in $(seq 30000 49999); do
      timeout 0.2 bash -c "exec 3<>/dev/tcp/$ip/$port" 2>/dev/null && printf '%s:%s\n' "$ip" "$port"
    done
  fi
}

phone_matches() {
  local id
  id=$(timeout 5 adb -s "$1" shell getprop ro.serialno 2>/dev/null | tr -d '\r') || return 1
  [[ "$id" == "$TRILL_PHONE_SERIAL" ]]
}

try_addresses() {
  local method=$1 address tried=()
  while read -r address; do
    [[ $address =~ ^([0-9.]+|\[[0-9a-fA-F:]+\]):[0-9]{1,5}$ ]] || continue
    tried+=("$address")
    timeout 8 adb connect "$address" >&2 || continue
    if phone_matches "$address"; then
      printf 'Phone found at %s (%s)\n' "$address" "$method" >&2
      mkdir -p "${cache%/*}" && printf '%s\n' "$address" >"$cache"
      # Drop transports left behind by ports that were not the phone.
      local other
      for other in "${tried[@]}"; do
        [[ $other == "$address" ]] || adb disconnect "$other" >/dev/null 2>&1 || true
      done
      printf '%s\n' "$address"
      return 0
    fi
  done < <(awk '!seen[$0]++')
  return 1
}

find_phone() {
  local address
  # USB or an already connected ADB transport needs no discovery.
  while read -r address; do
    if phone_matches "$address"; then
      printf 'Phone already connected as %s\n' "$address" >&2
      printf '%s\n' "$address"; return
    fi
  done < <(adb devices -l | awk '$2 == "device" {print $1}')
  if [[ -r $cache ]]; then try_addresses "last good address" <"$cache" && return; fi
  mdns_addresses | try_addresses mDNS && return
  scan_addresses | try_addresses "port scan" && return
  fail "Cannot find the phone. Turn on Wireless debugging on the phone (Settings > System > Developer options), keep it on the same Wi-Fi, or plug it in by USB."
}

if [[ $# == 1 && $1 == phone ]]; then
  [[ -n ${TRILL_PHONE_SERIAL:-} ]] || fail "Set TRILL_PHONE_SERIAL in .env.android to the paired phone's ro.serialno"
  serial=$(find_phone)
elif [[ $# == 2 && $1 == --serial && -n $2 ]]; then
  serial=$2
else
  fail "Usage: $0 [--check] phone | [--check] --serial ADB_SERIAL"
fi

adb devices -l | awk -v target="$serial" '$1 == target && $2 == "device" {print; found=1} END {exit !found}' ||
  fail "Selected ADB device is not connected and authorised"
: "${JAVA_HOME:?Set JAVA_HOME}" "${ANDROID_HOME:?Set ANDROID_HOME}"
export JAVA_HOME ANDROID_HOME
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/27.2.12479018}"
export PATH="$JAVA_HOME/bin:$PATH"
key="${TRILL_DEBUG_KEYSTORE:-$HOME/.config/trill-android/ci-debug.jks}"
[[ -r "$key" ]] || fail "Missing Trill signing key"
signer="$ANDROID_HOME/build-tools/36.0.0/apksigner"
expected=$(sed -n 's/^expected=//p' android/scripts/sign.sh)
[[ "$expected" =~ ^[0-9a-f]{64}$ ]] || fail "Invalid Trill signing pin"
package=com.trillplayer.android
work=$(mktemp -d)
trap 'rm -f -- "$work/installed.apk" "$work/signed.apk"; rmdir "$work"' EXIT
device=(adb -s "$serial")
base=$("${device[@]}" shell pm path "$package" | tr -d '\r' | sed -n 's/^package:\(.*\/base\.apk\)$/\1/p')
[[ -n "$base" ]] || fail "Trill is not installed on this device"
"${device[@]}" pull "$base" "$work/installed.apk"
"$signer" verify --print-certs "$work/installed.apk" |
  grep -Fx "Signer #1 certificate SHA-256 digest: $expected" ||
  fail "Installed Trill certificate did not match the project pin"

installed_version() {
  "${device[@]}" shell dumpsys package "$package" | tr -d '\r' | grep -E 'versionName=|lastUpdateTime='
}
before=$(installed_version)
printf '%s\n' "$before"
if (( check )); then exit 0; fi

(cd android && ./gradlew --offline :app:assemblePlayDebug)
TRILL_DEBUG_KEYSTORE_B64="$(base64 -w0 "$key")" \
  bash android/scripts/sign.sh \
    android/app/build/outputs/apk/play/debug/app-play-debug.apk "$work/signed.apk"
if [[ $1 == phone ]]; then
  phone_matches "$serial" || fail "Phone disconnected or changed during the build"
fi
result=$("${device[@]}" install -r "$work/signed.apk") || fail "$result"
printf '%s\n' "$result"
grep -Fxq Success <<<"$result" || fail "ADB did not confirm installation"
after=$(installed_version)
printf '%s\n' "$after"
[[ "$after" == *lastUpdateTime=* && "${before##*lastUpdateTime=}" != "${after##*lastUpdateTime=}" ]] ||
  fail "Could not verify a new installation time"
