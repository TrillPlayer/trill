#!/usr/bin/env bash
set -euo pipefail

root="$(cd -- "$(dirname -- "$0")/.." && pwd)"
revision=0583285880ddc579fbfbc083014b919046dca1a6
digest=428ed09788c66b24d454da5b8a2b9577df834e196d48cd1141af283b800caf3e
workspace="$root/.tooling/squeezelite-$revision"
archive="$workspace/source.tar.gz"
sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
ndk="${ANDROID_NDK_HOME:-$root/.tooling/android-ndk-r27c}"
: "${sdk:?Set ANDROID_HOME to the Android SDK directory}"
test -f "$ndk/source.properties" || { printf 'Android NDK r27c required at %s\n' "$ndk" >&2; exit 1; }

mkdir -p "$workspace"
if [[ ! -f "$archive" ]]; then
  curl --fail --silent --show-error --location --retry 2 \
    "https://codeload.github.com/CDrummond/squeezelite/tar.gz/$revision" -o "$archive.part"
  mv "$archive.part" "$archive"
fi
printf '%s  %s\n' "$digest" "$archive" | sha256sum --check --status
if [[ ! -d "$workspace/source/android" ]]; then
  mkdir -p "$workspace/source"
  tar -xzf "$archive" -C "$workspace/source" --strip-components=1
fi

upstream="$workspace/source/android"
# Upstream's pinned FFmpeg release is also available via HTTPS.
sed -i 's|http://ffmpeg.org/releases/|https://ffmpeg.org/releases/|' "$upstream/python/build/libs.py"
sed -i 's/return multiprocessing.cpu_count() \* 2/return min(multiprocessing.cpu_count(), 8)/' "$upstream/python/build/makeproject.py"
export CCACHE_DIR="$root/.tooling/ccache"
mkdir -p "$workspace/arm64"
ln -sfn "$upstream/src" "$workspace/src"
cd "$workspace/arm64"
python3 "$upstream/build.py" "$sdk" "$ndk" arm64-v8a --buildtype=release -Db_ndebug=true
install -D -m 0644 "$upstream/app/src/main/jniLibs/arm64-v8a/libsqueezelite.so" \
  "$root/app/src/main/jniLibs/arm64-v8a/libsqueezelite.so"

"$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip" --strip-unneeded \
  "$root/app/src/main/jniLibs/arm64-v8a/libsqueezelite.so"
