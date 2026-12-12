#!/usr/bin/env bash
# Build on Linux amd64 with Docker Buildx. No registry uploads.
set -euo pipefail
cd "$(dirname "$0")"
version=$(sed -n 's/^version: "\(.*\)"$/\1/p' trill_player/config.yaml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]
out=$(realpath -m "../out/trill-player-haos-$version")
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
app="$stage/trill_player"
mkdir -p "$app/translations"
cp trill_player/{config.yaml,Dockerfile,start.sh,players.sh,players.jq,DOCS.md,CHANGELOG.md} "$app/"
cp trill_player/translations/en.yaml "$app/translations/"
cp repository.yaml "$stage/"
cp ../../branding/light/app-icon-256.png "$app/icon.png"
cp ../../branding/light/logo-horizontal-transparent.png "$app/logo.png"
cp ../../slimproto-player/LICENSE "$app/"
docker buildx build --platform linux/amd64 -f build.Dockerfile \
    --output "type=local,dest=$app/bin" ../../slimproto-player
test -x "$app/bin/amd64/trill-player"
test -x "$app/bin/arm64/trill-player"
chmod -R u=rwX,go=rX "$app"
mkdir -p "$(dirname "$out")"
(cd "$stage" && tar -czf release.tar.gz repository.yaml trill_player)
mv "$stage/release.tar.gz" "$out.tar.gz"
sha256sum "$out.tar.gz"
