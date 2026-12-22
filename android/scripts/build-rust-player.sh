#!/usr/bin/env bash
set -euo pipefail

root="$(cd -- "$(dirname -- "$0")/.." && pwd)"
ndk="${ANDROID_NDK_HOME:-$root/.tooling/android-ndk-r27c}"
abi="${1:-arm64-v8a}"
[[ -z ${2:-} ]] || set -- "$1" "$(realpath -m "$2")"
case "$abi" in
  arm64-v8a) target=aarch64-linux-android; toolkit=aarch64-linux-android; linker=CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER ;;
  armeabi-v7a) target=armv7-linux-androideabi; toolkit=armv7a-linux-androideabi; linker=CARGO_TARGET_ARMV7_LINUX_ANDROIDEABI_LINKER ;;
  *) printf 'Unsupported Trill player ABI: %s\n' "$abi" >&2; exit 1 ;;
esac
clang="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/${toolkit}28-clang"
test -x "$clang" || { printf 'Android NDK r27c required at %s\n' "$ndk" >&2; exit 1; }

build="$root/.tooling/rust-player-build"
# Leave this machine's folders out of the library, so that others can rebuild it exactly.
sep=$'\x1f'
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$(dirname "$root")=/trill$sep--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"
# rust-toolchain.toml there picks the compiler.
cd "$root/rust-player"
env "$linker=$clang" cargo build --locked --target "$target" --target-dir "$build" --release
lib="$build/$target/release/libtrill_android_rust_player.a"
dest="${2:-$root/app/src/main/jniLibs/$abi/libtrill_rust_player.so}"
mkdir -p "$(dirname "$dest")"
"$clang" -shared -O2 -ffile-prefix-map="$root=/trill/android" -Wl,-z,max-page-size=16384 -Wl,--no-undefined -Wl,--build-id=none \
  "$root/rust-player/jni.c" "$lib" -laaudio -llog -ldl -lm -o "$dest"
bin="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin"
# Google Play uses the symbol tables to name the functions in crash reports.
if [[ -n ${TRILL_SYMBOLS:-} ]]; then
  mkdir -p "$TRILL_SYMBOLS"
  "$bin/llvm-objcopy" --strip-debug "$dest" "$TRILL_SYMBOLS/$(basename "$dest").sym"
fi
"$bin/llvm-strip" --strip-unneeded "$dest"
