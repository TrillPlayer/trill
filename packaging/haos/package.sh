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
cp trill_player/{config.yaml,Dockerfile,start.sh,players.sh,players.jq,power.sh,httpd.conf,DOCS.md,CHANGELOG.md} "$app/"
cp -r trill_player/www "$app/"
cp trill_player/translations/en.yaml "$app/translations/"
# Updating the lockfile requires a fresh review of distribution terms.
echo "e7cb8ca08a1a88fd980e45dbbea39d6a4cf2b44c6133869210d07d8737b3c098  ../../slimproto-player/Cargo.lock" | sha256sum --check
cp THIRD-PARTY.md "$app/"
cp repository.yaml "$stage/"
cp ../../branding/light/app-icon-256.png "$app/icon.png"
cp ../../branding/light/logo-horizontal-transparent.png "$app/logo.png"
cp ../../branding/dark/logo-horizontal-transparent.png "$app/logo-dark.png"
cp ../../slimproto-player/LICENSE{,-APACHE} "$app/"
docker buildx build --platform linux/amd64 -f build.Dockerfile \
    --output "type=local,dest=$app/bin" ../../slimproto-player
mv "$app/bin/licenses" "$app/licenses"
git -C ../../slimproto-player diff --quiet HEAD -- src Cargo.toml Cargo.lock
git -C ../../slimproto-player archive --format=tar.gz HEAD > "$app/licenses/player.tar.gz"
cp build.Dockerfile "$app/licenses/"
test -x "$app/bin/amd64/trill-player"
test -x "$app/bin/arm64/trill-player"
chmod -R u=rwX,go=rX "$app"
mkdir -p "$(dirname "$out")"
(cd "$stage" && tar -czf release.tar.gz repository.yaml trill_player)
mv "$stage/release.tar.gz" "$out.tar.gz"
sha256sum "$out.tar.gz"
