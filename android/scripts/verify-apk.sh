#!/bin/bash
set -euo pipefail
apk=$1
store=${2:?play or foss}
tools="$ANDROID_HOME/build-tools/36.0.0"
"$tools/apksigner" verify "$apk"
"$tools/zipalign" -c -P 16 4 "$apk"
badging=$("$tools/aapt" dump badging "$apk")
grep -F "package: name='com.trillplayer.android'" <<< "$badging"
grep -F "launchable-activity: name='com.trillplayer.android.MainActivity'" <<< "$badging"
grep -F "leanback-launchable-activity: name='com.trillplayer.tv.TvActivity'" <<< "$badging"
for abi in armeabi-v7a arm64-v8a; do
    for lib in trill_rust_player projectM-4 trill_milkdrop; do
        unzip -tq "$apk" "lib/$abi/lib$lib.so"
    done
done
! grep -F application-debuggable <<< "$badging"
# Only the play version may contain Google's proprietary libraries.
gms=$(unzip -p "$apk" 'classes*.dex' | grep -ac 'Lcom/google/android/gms/' || true)
case $store in
    play) (( gms > 0 )) ;;
    foss) (( gms == 0 )) ;;
    *) exit 2 ;;
esac
unzip -p "$apk" assets/licenses/relink.tar | tar -tf - | grep -E 'slimproto-player/src/lib.rs|projectm/src/libprojectM/ProjectM.cpp'
