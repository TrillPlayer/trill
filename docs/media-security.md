# Trill media isolation and parser testing

## Which decoder runs

Trill can send a file directly to the player, decode it inside the server using Symphonia, or start an external FFmpeg process. The Rust SlimProto player also uses Symphonia. A separate process shares the server account's permissions unless further restricted.

Trill normally sends compatible FLAC, MP3, Ogg Vorbis and Opus files directly. Its built-in decoder supports FLAC, MP3, AAC-LC, ALAC, Vorbis, mono/stereo Opus, WAV and AIFF. It can seek, resample and send PCM. FFmpeg can also handle a file when the built-in decoder fails before producing audio.

Keep FFmpeg installed for broad radio and podcast support, remote seeking, speech filters, bandwidth-saving MP3 and AAC, library conversions, saving plugin tracks, WavPack and APE. It also handles some jobs without decoding, including unwrapping MP4 audio and copying MP3 from a seek point. Without FFmpeg, basic compatible radio streams can still pass through, and local playback can use the other paths. Check the decisions in [the planner](../src/stream.rs) and [the player controller](../src/core.rs).

## Experimental playback without FFmpeg

Set `disable_ffmpeg = true` above all sections in a test configuration. This overrides even an explicit FFmpeg path. When FFmpeg is absent or disabled, browser playback uses `/usr/bin/lame` (Debian package `lame`) to encode a continuous 256 kbps MP3 stream from 44.1 kHz stereo PCM. The server keeps local files seekable. The [Symphonia adapter](https://github.com/aschey/symphonia-adapters) bundles the C libopus decoder through opusic-sys. Install CMake for builds and review the bundled source on upgrades.

For native network playback Trill parses bounded manifests in the server and fetches each resource via its restricted media HTTP client. A separate pipe worker running the Trill executable handles TS demultiplexing and audio decoding. The worker receives no URLs. Manifest references must stay on the same origin, with no nested redirects. Each manifest is limited to 512 KiB, each segment to 8 MiB. The shared player buffer limits read-ahead.

- HLS supports clear audio playlists with the `.m3u8` suffix, master selection, live refresh, AAC in MPEG-TS and fragmented MP4. Discontinuities, encryption, byte ranges and rendition switching are unsupported.
- DASH supports static, single-period `.mpd` presentations using an audio SegmentTemplate and finite SegmentTimeline. Dynamic manifests, BaseURL, DRM and range requests are unsupported.
- Plain browser radio can use streamable formats. MP4 with metadata at the end may require a seekable source. HE-AAC and individual commercial stations have not been verified.

Run `python3 scripts/test-native-audio.py target/debug/trill` on a Linux host with LAME, Bubblewrap and user namespaces. FFmpeg generates fixtures and checks the returned pitch independently. The temporary server has FFmpeg disabled, a private data directory and only loopback listeners. The release image keeps FFmpeg by default.

## Linux worker isolation

Trill probes the configured binary at startup through [Bubblewrap](https://github.com/containers/bubblewrap/blob/main/README.md) and prlimit. It looks for `/usr/bin/bwrap` and `/usr/bin/prlimit`. The host needs user namespaces, support for the Bubblewrap options in [media_worker.rs](../src/media_worker.rs) and an FFmpeg binary that runs with the exposed system libraries. A wrapper script, custom loader or additional libraries outside these paths may fail the probe. The probe runs at server startup, outside `--check-config`.

**For production, require isolation.** Put this at the top level of the TOML file before any section headers, after verifying the prerequisites on the target host.

```toml
require_ffmpeg_sandbox = true
```

With this setting, if the media sandbox probe fails, Trill refuses to start. FFmpeg itself remains optional. The compatibility default is false. If the probe fails in that mode, Trill logs a warning and uses the ordinary process launcher. Verify the startup message `Media sandbox active`. Trill never retries an individual failed media job outside the selected policy.

| Job | Access inside successful sandbox |
|---|---|
| Local file, seek, transcode or decoder fallback | Read-only access to the selected file. Separate network namespace. |
| Browser bridge | Trill retrieves its own stream with redirects and proxies disabled. External workers use pipes and separate network namespaces. |
| Keep a plugin song | Read-only audio and optional artwork plus one pre-created writable output file. Separate network namespace. Exclusive publication of the finished file. |
| Native internet decoder and LAME | Only pipes and the runtime libraries. Separate network namespace. |
| FFmpeg internet radio, HLS and recorded internet media | Host network plus resolver and certificate files. No library, home or Trill data directories mounted. |

Workers have read-only access to FFmpeg, library directories, the dynamic loader cache, null and random devices. Trill clears the inherited environment and supplies a minimal PATH and locale. In the sandbox, each job has 1 GiB of virtual address space, 128 descriptors, no core dumps, 1 GiB per regular output file and two hours of CPU time. Long, CPU-intensive sessions can reach that cumulative limit. FFmpeg receives a 64 MiB single-allocation ceiling and thread settings. These are per-job limits. They do not impose an aggregate CPU, disk, network or memory budget. A plugin save times out after three minutes.

**Internet workers can still reach destinations accessible to the host.** Initial URL validation and the [FFmpeg protocol list](https://ffmpeg.org/ffmpeg-protocols.html) do not constrain independent DNS resolution, redirects, HLS segments or key requests to public IPs. The next isolation step is a dedicated network policy for internet workers. Deny local, private, metadata and management destinations for IPv4 and IPv6 except approved media endpoints and required DNS. Test this in an isolated environment with fake DNS and private canary listeners, including redirects, segments and keys. Avoid blocking Trill's own player traffic. The separate browser and local jobs do not need these internet permissions.

The sandbox does not protect in-process Symphonia, artwork or metadata code. Limits in Trill apply at specific boundaries. For example, an embedded cover may already have been parsed by the tag library before Trill checks its size. The artwork reader skips symlinked folder covers and caps source files at 16 MiB. Resizing and uploads reject images above 24 megapixels or 8192 pixels on either axis. Unusual high-resolution art may need resizing. Restrict local library writers. Checking paths and later mounting them leaves a race against a writer who can replace paths during a job.

## Repeatable checks

Use a disposable checkout or test environment with no household credentials. The smoke tests start their own loopback services. The sandbox test requires the real Linux namespace features. It generates a temporary MP3, seeks it, checks that an unbound file cannot be read and confirms the isolated worker cannot reach a loopback listener.

```sh
cargo test --locked --offline
cargo test --locked --offline --manifest-path relay/Cargo.toml
cargo test --locked --offline --manifest-path slimproto-player/Cargo.toml
cargo test --locked --offline media_worker::tests::sandbox_playback -- --ignored --exact
cargo build --locked --offline
cargo build --locked --offline --manifest-path relay/Cargo.toml
python3 scripts/security-smoke.py
python3 scripts/smoke-test.py --require-sandbox target/debug/trill
```

### Coverage-guided fuzzing

`python3 scripts/fuzz.py --seconds 60` runs both suites sequentially, with a time budget per suite excluding compilation. Use `--target server` or `--target player` to run just one. The runner uses stable Rust, Cargo's offline test profile, Python 3, Clang's Linux compiler-rt [libFuzzer](https://llvm.org/docs/LibFuzzer.html) archive and libstdc++. It instruments the Trill crates with LLVM coverage and comparison tracing. It does not rebuild every dependency with sanitizers. The compiler-rt build may warn that optional sanitizer callbacks are absent. This is not an AddressSanitizer run.

* The server suite covers SlimProto client and discovery parsing, Cast protobuf, podcast feeds, HLS timing, image headers, small image decoding, plugin track metadata, URL policy, Unicode artist credits, FLAC frame headers and tag probing.
* The player suite checks that fragmented and coalesced SlimProto frames agree, validates stream destinations, and exercises HTTP framing and bounded PCM reads.
* Inputs are at most 4096 bytes, with a five-second per-input timeout. Each runner has a virtual-memory limit, RSS budget, lowered scheduling priority and an overall timeout. It uses synthetic seeds and no live network connections.
* Keep the generated corpora under `target/fuzz/{server,player}/corpus`. Each target writes `last.log` and any failure artifacts alongside the corpus. Save a failing input before rerunning. Copy it into the appropriate corpus to replay during initialization. Reduce it to a regression test before committing. Do not use private traffic or user files as seeds.
* For continuous coverage, run short jobs on changes and longer jobs on an isolated runner with persistent corpora and disk quotas. No recurring task or hosted CI is installed by this change. Exercise full codecs, native libraries, large inputs, and longer multi-client scenarios separately.
