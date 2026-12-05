# Trill for Android

Status: ARM64 debug build and server download contract ready for the phone pilot. Target a signed APK for household adults next week, subject to the release checks below.

Keep the Android project under `android/` in this repository. Offline downloads, device pairing and progress reconciliation need coordinated changes to the Rust server and native client. Keeping them together lets both sides of those contracts be tested and released together. The Android app will have its own Gradle build.

## Decisions for the first release

| Area | First-release scope |
| --- | --- |
| Audience | Household adults with their own Trill listener profiles. Use a signed household APK with an update path. Child support and public distribution are later decisions. |
| Player | The phone is a full Trill player on the home network. It can start or join sync groups with existing Squeezebox and squeezelite players and control other rooms. |
| Away from home | Show and play completed downloads only, including when the phone has mobile internet. Use the same Downloads view on the home network if Trill is temporarily unreachable. |
| Offline selection | An opt-in rule keeps the current audiobook downloaded for each listener. Listeners can also download selected tracks, albums and audiobooks manually. Queue snapshots and podcast downloads are later work. |

## Playback

Bundle the server’s web frontend for the library, search, queue and player. Add a Downloads view using the same web styles and keep the download and playback services native. Let a Media3 `MediaSessionService` own playback, audio focus, background operation and lock-screen or headset controls. Use Media3 ExoPlayer for downloaded files. For the home player, expose Trill state and commands to the same media session with a small `SimpleBasePlayer` adapter. Trill stays authoritative for the home queue and transport state. When standalone playback loses the home connection, continue from a ready download if available. If grouped playback loses the connection, show the interruption and let the listener choose whether to play a downloaded copy on the phone. [Media3 background playback](https://developer.android.com/media/media3/session/background-playback) · [Media3 player interface](https://developer.android.com/media/media3/session/player)

Start with Craig Drummond's Android port of squeezelite. Its published Android build can test compatibility with Trill immediately, while the Gradle and NDK build already produces an embeddable native library with JNI start/stop and an AAudio output path. Pin the source revision and build the engine into the Trill APK. Keep its process-wide signal handlers and exit paths away from the app UI by adapting the native lifecycle or isolating the engine in a playback process. Verify clean stop, restart and route changes. Record the GPLv3 source and build instructions alongside the APK release. [Android port](https://github.com/CDrummond/squeezelite/tree/android) · [Native build](https://raw.githubusercontent.com/CDrummond/squeezelite/android/android/meson.build) · [JNI start/stop](https://raw.githubusercontent.com/CDrummond/squeezelite/android/android/src/android.c)

Trill estimates each player's clock from SlimProto status messages, schedules starts, and corrects drift using reported playback position. The standard APK uses the Rust player. Compare it with the Squeezelite build on household hardware before release. Check what the Android backend reports against the sound leaving the device, including output latency and AAudio frame timestamps. [Trill sync engine](../src/core/sync.rs) · [Android audio timestamps](https://developer.android.com/ndk/reference/group/audio#aaudiostream_gettimestamp) · [Rust player](../slimproto-player)

The gate is reliable sync with at least one household Squeezebox and one existing squeezelite player. Compare start, seek, pause/resume, gapless transitions and late join against a wired squeezelite baseline on the same network. Use recorded clicks to measure offset and drift over an hour under normal Wi-Fi conditions and with the screen locked. Start with a provisional target of 10 ms or better at the 95th percentile for repeatable wired or built-in routes, subject to the baseline. Test Bluetooth separately since delay can change with the route. Detect route changes and rebuffer or rejoin where necessary. Check lossless FLAC where the output supports it, plus MP3 and AAC for the existing library and feeds.

## Downloads and listening progress

- The **Downloads** screen shows what is ready, what is still transferring and how much storage it uses. Offer Wi-Fi-only and storage limits, manual removal, and pause/resume for large transfers.
- **Keep my current book downloaded** follows the listener's most recently played unfinished audiobook. Prioritize the chapter at the saved position, then download the whole book. Show when the complete book is ready for a trip. Replace the previous automatic download once the new book is ready and the previous book is idle. A manual download keeps either book independently of the rule.
- Use Room over SQLite for saved artists, albums, tracks, books, chapters, artwork references and progress. Keep the audio and artwork in app-private persistent files. Use the database to show what is ready and search downloaded media. Reuse files when the same listener downloads a book manually and through the automatic rule. [Room persistence](https://developer.android.com/training/data-storage/room)
- Use WorkManager for deferrable checks and interrupted transfers, and Android's user-initiated transfer jobs where supported for long manual downloads with progress. Download chapters and tracks to partial files and resume by byte range only when the server's content revision still matches. Check the expected size before making the file available to the player. [Android background transfer options](https://developer.android.com/develop/background-work/background-tasks/data-transfer-options)
- Save audiobook progress on the phone as a chapter ID and offset, together with the listening event and the server revision the device last saw. Upload with retry-safe event IDs on return home. Preserve the newer listening session when another device has also made progress, with a choice of position if the sessions conflict. Test intentional rewinds, restarts, interrupted uploads and device clock changes.

## Server contract

Reuse Trill's JSON-RPC commands for the library, search, player, group and queue operations. Add versioned endpoints in the existing Rust/Axum server for pairing a device to a listener, getting a download manifest, downloading seekable media by stable IDs and content revision, and reconciling offline progress. Use the existing SlimProto stream for home player sessions. Give the download endpoint byte range support and check listener authorization on each transfer. [Trill HTTP routes](../src/http.rs)

Pair devices on the home network with household approval and revocable credentials stored with Android's platform protections. Keep the phone's player identity stable across address changes. Verify presence on the paired home network before showing live library and player controls. Send server requests and transfers only over the home connection. Require adult authorization at pairing and on server requests, keep downloads scoped to the signed-in listener, and test that child and guest profiles cannot pair for this release.

## Delivery order

1. **First two days** — Prove phone-to-room sync on household hardware. Validate background audio, FLAC playback and recovery after Wi-Fi or output changes. Decide on the playback engine and test on the oldest adult phone we intend to support.
2. **Build the household workflow** — Implement pairing, browsing, search, player selection, group controls, queue, now playing and audiobook resume. Add manual downloads, the current-book rule, and local progress reconciliation. Prioritize these core flows for next week.
3. **Release checks** — Repeat sync tests with the screen locked. Play a complete download in airplane mode and after restarting the phone. Verify that cellular access away from home shows only downloads, interrupted transfers resume at home, and conflicting progress is preserved. Check headset controls, profile switching and denied pairing. Install and update a signed APK on a physical phone before handing it to the household.

Release when the sync, offline playback, progress, access and APK update checks pass. If the audio prototype misses the sync target, revisit the date with measurements from the household devices.
