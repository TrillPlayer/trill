#!/bin/bash
# Build one portable archive from the same three tested Debian payloads.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${TRILL_OUT:-"$PWD/packaging/out"}
arch=${1:-$(dpkg --print-architecture)}
case "$arch" in amd64|arm64) ;; *) exit 2;; esac
v=$(python3 packaging/version.py)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
for name in trill trill-player trill-relay; do
    deb="$out/${name}_${v}_$arch.deb"
    test "$(dpkg-deb -f "$deb" Architecture)" = "$arch"
    test "$(dpkg-deb -f "$deb" Version)" = "$v"
    dpkg-deb -x "$deb" "$stage"
done
archive="$out/trill-$v-linux-$arch.tar.gz"
tar --sort=name --owner=0 --group=0 -czf "$archive" \
    -C "$stage/usr/bin" trill trill-player trill-relay -C "$stage/usr/share" doc
echo "$archive"
