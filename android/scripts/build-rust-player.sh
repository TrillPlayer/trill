#!/usr/bin/env bash
set -euo pipefail

root="$(cd -- "$(dirname -- "$0")/.." && pwd)"
ndk="${ANDROID_NDK_HOME:-$root/.tooling/android-ndk-r27c}"
abi="${1:-arm64-v8a}"
case "$abi" in
  arm64-v8a) target=aarch64-linux-android; toolkit=aarch64-linux-android; linker=CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER ;;
  armeabi-v7a) target=armv7-linux-androideabi; toolkit=armv7a-linux-androideabi; linker=CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER ;;
  *) printf 'Unsupported Trill player ABI: %s\n' "$abi" >&2; exit 1 ;;
esac
clang="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/${toolkit}28-clang"
test -x "$clang" || { printf 'Android NDK r27c required at %s\n' "$ndk" >&2; exit 1; }

build="$root/.tooling/rust-player-build"
env "$linker=$clang" cargo build --manifest-path "$root/rust-player/Cargo.toml" --locked --target "$target" --target-dir "$build" --release
lib="$build/$target/release/libtrill_android_rust_player.a"
dest="${2:-$root/app/src/main/jniLibs/$abi/libtrill_rust_player.so}"
mkdir -p "$(dirname "$dest")"
"$clang" -shared -O2 -Wl,-z,max-page-size=16384 -Wl,--no-undefined \
  "$root/rust-player/jni.c" "$lib" -laaudio -llog -ldl -lm -o "$dest"
"$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip" --strip-unneeded "$dest"
