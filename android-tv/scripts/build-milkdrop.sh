#!/usr/bin/env bash
# Build projectM (the MilkDrop engine, LGPL-2.1) as its own shared library and
# Trill's small JNI wrapper beside it, for the selected Android ABI.
#   build-milkdrop.sh <output directory> <abi>
set -euo pipefail

tv="$(cd -- "$(dirname -- "$0")/.." && pwd)"
ndk="${ANDROID_NDK_HOME:?ANDROID_NDK_HOME must point at NDK r27c}"
out="${1:?output directory}"
source="$tv/.tooling/projectm"
abi="${2:?Android ABI}"
case "$abi" in
  armeabi-v7a) triple=armv7a-linux-androideabi ;;
  arm64-v8a) triple=aarch64-linux-android ;;
  *) exit 2 ;;
esac
build="$tv/.tooling/projectm-build-$abi"
test -f "$source/CMakeLists.txt" || {
  printf 'projectM v4.1.8 source required at %s (see android-tv/README.md)\n' "$source" >&2
  exit 1
}

# Trill's change to projectM (LGPL: the patch is the modified source).
patch="$tv/milkdrop/projectm-beat-sensitivity.patch"
if ! git -C "$source" apply --reverse --check "$patch" 2>/dev/null; then
  git -C "$source" apply "$patch"
fi

cmake -S "$source" -B "$build" -G Ninja -Wno-dev -Wno-deprecated \
  -DCMAKE_TOOLCHAIN_FILE="$ndk/build/cmake/android.toolchain.cmake" \
  -DANDROID_ABI="$abi" -DANDROID_PLATFORM=android-28 -DANDROID_STL=c++_static \
  -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=ON \
  -DENABLE_SYSTEM_PROJECTM_EVAL=OFF -DENABLE_PLAYLIST=OFF -DENABLE_DEBUG_POSTFIX=OFF \
  -DBUILD_TESTING=OFF -DBUILD_DOCS=OFF -DCMAKE_SHARED_LINKER_FLAGS="-Wl,-z,max-page-size=16384" >/dev/null
cmake --build "$build" --parallel 4

engine="$(find "$build" -name 'libprojectM-4.so' | head -1)"
headers="$(dirname "$(find "$build" "$source/src/api/include" -name 'projectM_export.h' | head -1)")"
mkdir -p "$out"
cp "$engine" "$out/libprojectM-4.so"
clang="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/${triple}28-clang"
"$clang" -shared -O2 -Wl,-z,max-page-size=16384 -Wl,--no-undefined \
  -I"$source/src/api/include" -I"$headers" -I"$build/src/api/include" \
  "$tv/milkdrop/milkdrop.c" -L"$out" -lprojectM-4 -lGLESv3 -llog -o "$out/libtrill_milkdrop.so"
strip="$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-strip"
"$strip" --strip-unneeded "$out/libprojectM-4.so" "$out/libtrill_milkdrop.so"
