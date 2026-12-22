#!/bin/bash
# Get what trill-player links against on a GitHub runner, without the headers
# or the 30 packages that libpulse-dev brings.
#   packaging/ci-libs.sh DIR    DIR gets libpulse.so and libasound.so
set -euo pipefail
dir=${1:?directory for the link names}
packages=(libpulse0 libasound2t64)
apt() { sudo timeout "$1" apt-get -o Acquire::Languages=none -o Acquire::http::Timeout=15 -o Acquire::Retries=2 "${@:2}"; }
get() { apt 45 update -q && apt 45 install -qy --no-install-recommends --download-only "${packages[@]}"; }

if ! get; then
    # GitHub's own mirror is sometimes too slow to use. Ask Ubuntu directly.
    echo "The usual Ubuntu mirror is slow or down. Trying another." >&2
    sudo sed -i 's|azure\.archive\.ubuntu\.com|archive.ubuntu.com|g' /etc/apt/apt-mirrors.txt 2>/dev/null || true
    get || { sleep 20; get; }
fi
sudo apt-get install -qy --no-install-recommends "${packages[@]}"

mkdir -p "$dir"
libs=/usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH 2>/dev/null || gcc -dumpmachine)
ln -sf "$libs/libpulse.so.0" "$dir/libpulse.so"
ln -sf "$libs/libasound.so.2" "$dir/libasound.so"
test -e "$dir/libpulse.so" && test -e "$dir/libasound.so"
