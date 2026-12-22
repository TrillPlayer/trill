#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
out="$1/licenses"
mkdir -p "$out"
rm -f -- "$out/relink.tar.gz"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
python3 packaging/licenses/rust.py android/rust-player/Cargo.toml "$stage/rust" --filter-platform aarch64-linux-android
cp packaging/licenses/{Apache-2.0,GPL-3.0,MPL-2.0} LICENSING.md slimproto-player/LICENSE android/NOTICES.md branding/fonts/OFL.txt "$out"
project=android-tv/.tooling/projectm
cp "$project/LICENSE.txt" "$out/projectM-LGPL-2.1.txt"
cp "$project/vendor/projectm-eval/LICENSE.md" "$out/projectm-eval-MIT.md"
# Include the actual patched source, generated parser and native wrappers.
# Sorted, undated and unowned, so that others can rebuild the APK exactly.
tar --sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner --mode=a=rX,u+w -cf "$out/relink.tar" --exclude=.git --exclude=.github --exclude=target --exclude=projectm/docs --exclude=projectm/background.png --exclude=projectm/presets/tests --exclude='*.pyc' \
    slimproto-player/{src,Cargo.toml,Cargo.lock,LICENSE,LICENSE-APACHE} \
    android/rust-player/{src,slimproto-player,Cargo.toml,Cargo.lock,rust-toolchain.toml,jni.c} android/scripts/build-rust-player.sh \
    android-tv/{milkdrop,scripts,presets} "$project" -C "$stage" rust
