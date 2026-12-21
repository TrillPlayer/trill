# Trill for Android

The Trill app is licensed under GPL-3.0-or-later, with an exception for
Google Cast. See LICENSING.md and GPL-3.0. Its source is at
https://github.com/TrillPlayer/trill.

The Trill SlimProto engine (LGPL-2.1-only) and projectM 4.1.8 (LGPL 2.1)
are free software provided without warranty. Trill modifies projectM's beat
response. The Android Rust wrapper is Apache-2.0. The original Trill presets
are supplied under Apache-2.0. Nunito uses the SIL Open Font License.

The APK includes both libraries' corresponding source, native wrappers,
build scripts and the projectM patch in assets/licenses/relink.tar.
The rust directory contains dependency notices, including WHATWG data
terms and exact MPL-covered Symphonia sources. Library modification and
reverse engineering to debug modifications are permitted.

To replace either native library, unpack the source archive on Linux,
make your changes, set ANDROID_NDK_HOME to r27c and install CMake, Ninja,
Rust with aarch64-linux-android and armv7-linux-androideabi, and Git.
Run the following for each ABI, arm64-v8a and armeabi-v7a.

    android/scripts/build-rust-player.sh "$abi" "lib/$abi/libtrill_rust_player.so"
    android-tv/scripts/build-milkdrop.sh "lib/$abi" "$abi"

In a copy of the APK replace the corresponding lib/ entries uncompressed
(zip -0). Align with Android SDK zipalign -P 16 -f 4 and sign with apksigner
using your own key. Install on a test device without a differently signed
copy. No Trill signing key is needed. The Java and Kotlin application uses
the native libraries through JNI. This does not grant trademark rights in
the Trill name, or rights to third-party content or external preset collections.
