#!/bin/bash
# Build Trill's own F-Droid repository from published GitHub releases, into a
# trill-website checkout. It publishes nothing: that happens when the website's
# main branch is pushed.
#
#   packaging/fdroid/update-repo.sh SITE              the newest three releases
#   packaging/fdroid/update-repo.sh SITE v0.1.8 ...   only these releases
#   packaging/fdroid/update-repo.sh --new-key         create the repository key
#
# Needs fdroidserver 2.4, the Android build tools, gh or network access to
# GitHub, and the repository key. That key signs the list of versions, not the
# app. Phones remember it, so losing it means everyone adds the repository again.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
app=com.trillplayer.android
address=https://trillplayer.com/fdroid/repo
releases=https://github.com/TrillPlayer/trill/releases/download
keys=${TRILL_FDROID_KEYS:-$HOME/.config/trill-android}
keystore=$keys/fdroid-repo.p12
password=$keys/fdroid-repo.password
die() { echo "update-repo: $*" >&2; exit 1; }

if [[ ${1:-} == --new-key ]]; then
    [[ ! -e $keystore && ! -e $password ]] || die "$keystore already exists"
    mkdir -p "$keys"
    umask 077
    python3 -c 'import secrets; print(secrets.token_urlsafe(32))' > "$password"
    keytool -genkeypair -storetype PKCS12 -keystore "$keystore" -alias repo \
        -storepass:file "$password" -keyalg RSA -keysize 4096 -sigalg SHA256withRSA \
        -validity 10950 -dname "CN=Trill F-Droid repository"
    echo "Created $keystore. Back it up with $password."
    exit
fi

site=$(cd "${1:?website checkout}" && pwd)
shift
[[ -f $site/src/pages/index.astro ]] || die "$site isn't a trill-website checkout"
[[ -f $keystore && -f $password ]] || die "no repository key in $keys"
if (( $# )); then
    tags=("$@")
else
    mapfile -t tags < <(curl -fsSL "https://api.github.com/repos/TrillPlayer/trill/releases?per_page=30" | python3 -c '
import json, sys
tags = [r["tag_name"] for r in json.load(sys.stdin) if not r["draft"]
        and any(a["name"] == "trill-%s-android-foss.apk" % r["tag_name"] for a in r["assets"])]
tags.sort(key=lambda t: [int(n) for n in t[1:].split(".")], reverse=True)
print("\n".join(tags[:3]))')
fi
[[ -n ${tags[0]:-} ]] || die "no release has an F-Droid APK"

work=$(mktemp -d "${TMPDIR:-/tmp}/trill-fdroid.XXXXXX")
trap 'rm -rf "$work"' EXIT
repo=$site/public/fdroid/repo
mkdir -p "$work/repo" "$work/metadata/$app"

# The app's own signing key, from the recipe. Anything else is refused.
signer=$(sed -n 's/^AllowedAPKSigningKeys: //p' "$here/$app.yml")
[[ $signer =~ ^[0-9a-f]{64}$ ]] || die "no signing key in the recipe"
for tag in "${tags[@]}"; do
    [[ $tag =~ ^v[0-9]+(\.[0-9]+)+$ ]] || die "$tag isn't a release tag"
    apk=$work/repo/trill-$tag-android-foss.apk
    curl -fsSL -o "$apk" "$releases/$tag/${apk##*/}"
    apksigner verify --print-certs "$apk" 2>/dev/null |
        grep -qF "certificate SHA-256 digest: $signer" || die "$tag has the wrong signature"
    echo "$tag: signature checked"
done

# Store text and screenshots come from fastlane/, the rest from the recipe
# without its build instructions.
cp -r "$root/fastlane/metadata/android/en-US" "$work/metadata/$app/"
sed '/^RepoType:/,/^AllowedAPKSigningKeys:/{/^AllowedAPKSigningKeys:/!d}; /^AutoUpdateMode:/,$d' \
    "$here/$app.yml" > "$work/metadata/$app.yml"
cp "$root/fastlane/metadata/android/en-US/images/icon.png" "$work/trill.png"
# The published index holds the date each version was added.
[[ ! -f $repo/index-v2.json ]] || cp "$repo/index-v2.json" "$work/repo/"

export TRILL_FDROID_PASSWORD
TRILL_FDROID_PASSWORD=$(< "$password")
(umask 077; cat > "$work/config.yml" <<CONFIG
repo_url: $address
repo_name: Trill
repo_description: Trill for Android phones and Android TV, from the people who make it.
repo_icon: trill.png
archive_older: 0
keystore: $keystore
repo_keyalias: repo
keystorepass: {env: TRILL_FDROID_PASSWORD}
keypass: {env: TRILL_FDROID_PASSWORD}
CONFIG
)
(cd "$work" && fdroid update --pretty)

fingerprint=$(keytool -list -v -keystore "$keystore" -alias repo -storepass:file "$password" 2>/dev/null |
    sed -n 's/^.*SHA256: //p' | head -1 | tr -d ':' | tr 'A-F' 'a-f')
[[ $fingerprint =~ ^[0-9a-f]{64}$ ]] || die "can't read the repository key's fingerprint"
details=$site/src/data/fdroid.json
if [[ -f $details ]]; then
    grep -qF "$fingerprint" "$details" || die "the website names a different repository key"
else
    mkdir -p "${details%/*}"
    printf '{\n  "address": "%s",\n  "fingerprint": "%s"\n}\n' "$address" "$fingerprint" > "$details"
fi

# The website streams the APKs from GitHub, because Cloudflare Pages refuses
# files over 25 MiB. F-Droid's generated page is replaced by the website's own.
rm -f "$work"/repo/*.apk "$work"/repo/index.{html,css,png}
rm -rf "$work"/repo/{status,icons-*} "$repo"
mkdir -p "${repo%/*}"
cp -r "$work/repo" "$repo"
echo "Wrote $repo for ${tags[*]}. Fingerprint $fingerprint"
