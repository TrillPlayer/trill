#!/bin/bash
# Package the same native binaries checked by the Debian build.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${TRILL_OUT:-"$PWD/packaging/out"}
arch=$(dpkg --print-architecture)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
for name in trill-relay trill-player trill; do
    deb="$out/${name}_${version}_$arch.deb"
    test "$(dpkg-deb -f "$deb" Architecture)" = "$arch"
    test "$(dpkg-deb -f "$deb" Version)" = "$version"
    dpkg-deb -x "$deb" "$stage/$name"
    tar -xzf "$out/$name-$version-linux-$arch.tar.gz" -C "$stage" "$name" --to-stdout | cmp - "$stage/$name/usr/bin/$name"
    image="trillplayer/$name:$version"
    docker build --target "$name" --label "org.opencontainers.image.version=$version" \
        -f packaging/docker/Dockerfile -t "$image" "$stage/$name"
    test "$(docker image inspect "$image" -f '{{.Architecture}}')" = "$arch"
    flag=--help
    if [[ $name == trill-relay ]]; then flag=--version; fi
    docker run --rm --read-only --network none --cap-drop ALL --security-opt no-new-privileges "$image" "$flag"
    docker save "$image" | gzip -1 > "$out/$name-$version-docker-$arch.tar.gz"
done
