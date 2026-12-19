# Trill media isolation and parser testing

## Which decoder runs

Trill doesn't use FFmpeg. It sends a file directly to the player when the player can play it, and otherwise hands it to a worker process: the Trill executable started as `trill --audio-job JOB`, in the sandbox described below. The server process itself parses no audio. Release builds abort on a panic, so a crafted file that trips a decoder ends only that worker.

The worker decodes with pure-Rust code wherever it can:

| Format | Decoder |
|---|---|
| FLAC, MP3 (and MP1/MP2), AAC-LC, ALAC, Vorbis, WAV, AIFF, PCM; MP4, Matroska/WebM, Ogg, ADTS | [Symphonia](https://github.com/pdeljanov/Symphonia) |
| HE-AAC v1 and v2 (radio), AAC in MP4 and ADTS | [rusty_aac](https://crates.io/crates/rusty_aac) |
| WavPack 4 and 5 (lossless, up to stereo) | [wavicle](https://crates.io/crates/wavicle) |
| Monkey's Audio (APE) | [ape-decoder](https://crates.io/crates/ape-decoder) |
| Opus | The C libopus, through [the Symphonia adapter](https://github.com/aschey/symphonia-adapters) (opusic-sys). Install CMake for builds and review the bundled source on upgrades. It runs only in the worker. |

The worker also does everything FFmpeg used to: resampling (rubato), downmixing, the sound settings (balance, softening and evening out speech, in [the DSP stage](../src/audio/dsp.rs)), AAC encoding for remote players (rusty_aac), FLAC encoding (flacenc) for decoded audio sent to players that take FLAC (a fifth of the size of raw PCM, which poor Wi-Fi can't always carry), unwrapping MP4 audio to ADTS, copying MP3 from a seek point, and re-wrapping a kept plugin song into a plain MP4 or Ogg Opus file. MP3 encoding uses the standalone `/usr/bin/lame` (Debian package `lame`), fed PCM through a pipe, in its own sandbox. Check the decisions in [the planner](../src/stream.rs) and [the player controller](../src/core.rs).

WavPack hybrid (lossy plus correction file), WavPack with more than two channels, DSD and 8-bit WavPack are refused. The household library has none.

## Internet audio

For network playback Trill parses bounded manifests in the server and fetches each resource via its restricted media HTTP client. The worker receives the bytes on a pipe and never a URL. Manifest references must stay on the same origin, with no nested redirects. Each manifest is limited to 512 KiB, each segment to 8 MiB. The shared player buffer limits read-ahead.

- HLS supports clear audio playlists with the `.m3u8` suffix, master selection, live refresh, AAC (including HE-AAC) in MPEG-TS and fragmented MP4, and program dates for showing when a moment was broadcast. Discontinuities, encryption, byte ranges and rendition switching are unsupported.
- DASH supports static, single-period `.mpd` presentations using an audio SegmentTemplate and finite SegmentTimeline. Dynamic manifests, BaseURL, DRM and range requests are unsupported.
- Plain radio streams in MP3, AAC, HE-AAC, Ogg Vorbis, Ogg Opus and FLAC decode in the worker. For a Trill player that decodes AAC, the worker reads the ADTS headers of an AAC-LC stream and copies its frames through without decoding them. MP4 with metadata at the end may need a seekable source.
- Podcast episodes start part-way by skipping decoded audio up to the resume point.

Run `python3 scripts/test-native-audio.py target/debug/trill` on a Linux host with LAME, Bubblewrap and user namespaces. FFmpeg generates fixtures and checks the returned pitch independently, so the test still needs it; Trill does not. The temporary server has a private data directory and only loopback listeners.

## Limits on every worker job

A job names one input (a bound file or a pipe) and one output kind. The worker reads at most 4 Mi samples per decoded block, gives up after 64 damaged packets (or the first, when checking that a tag write left the audio alone), checks channel counts (1 to 8) and sample rates (1 kHz to 768 kHz), skips WavPack blocks above 16 MiB and caps a re-wrapped plugin song at 512 MiB. Embedded cover art is not decoded.

## Linux worker isolation

Trill probes its own executable at startup through [Bubblewrap](https://github.com/containers/bubblewrap/blob/main/README.md) and prlimit, running `trill --version` in the sandbox. It looks for `/usr/bin/bwrap` and `/usr/bin/prlimit`. The host needs user namespaces and support for the Bubblewrap options in [media_worker.rs](../src/media_worker.rs). The probe runs at server startup, outside `--check-config`.

**For production, require isolation.** Put this at the top level of the TOML file before any section headers, after verifying the prerequisites on the target host.

```toml
require_media_sandbox = true
```

With this setting, if the media sandbox probe fails, Trill refuses to start. The compatibility default is false. The old name `require_ffmpeg_sandbox` still works, with a warning; `ffmpeg` and `disable_ffmpeg` are ignored with a warning. If the probe fails in that mode, Trill logs a warning and uses the ordinary process launcher. Verify the startup message `Media sandbox active`. Trill never retries an individual failed media job outside the selected policy.

| Job | Access inside successful sandbox |
|---|---|
| Local file: decode, seek, convert, encode AAC, unwrap MP4 | Read-only access to the selected file. Output on a pipe. Separate network namespace. |
| LAME (MP3 for the browser and low-bandwidth players) | PCM on a pipe. Separate network namespace. |
| Keep a plugin song | Read-only cached audio. The re-wrapped file comes back on a pipe; the server writes the tags and cover with lofty and publishes the file exclusively. Separate network namespace. |
| Internet radio, HLS, podcasts | Only pipes and the runtime libraries. The server does the fetching. Separate network namespace. |

Workers have read-only access to the Trill executable (bound at `/worker`; at startup the server keeps a hard link or copy of its own build in `worker/` under the data directory and runs workers from that, so a rebuild that replaces the installed file doesn't stop them until the next restart), system library directories, the dynamic loader cache, null and random devices. Trill clears the inherited environment and supplies a minimal PATH and locale. In the sandbox, each job has 1 GiB of virtual address space, 128 descriptors, no core dumps, 1 GiB per regular output file, two hours of CPU time and at most 32 processes. The process cap is set inside the sandbox by a bound copy of `prlimit` (`/prlimit`), because outside it would count every process of the server's account, and the job can't raise it. Long, CPU-intensive sessions can reach that cumulative limit. These are per-job limits. They do not impose an aggregate CPU, disk, network or memory budget. A plugin save times out after three minutes.

No worker has network access. Internet media is fetched by the server's restricted media HTTP client, which checks every destination, so no worker can be steered at local, private, metadata or management addresses.

The sandbox does not protect in-process artwork or metadata code (lofty reads tags in the server). Limits in Trill apply at specific boundaries. For example, an embedded cover may already have been parsed by the tag library before Trill checks its size. The artwork reader skips symlinked folder covers and caps source files at 16 MiB. Resizing and uploads reject images above 24 megapixels or 8192 pixels on either axis. Unusual high-resolution art may need resizing. Restrict local library writers. Checking paths and later mounting them leaves a race against a writer who can replace paths during a job.

## Repeatable checks

Use a disposable checkout or test environment with no household credentials. The smoke tests start their own loopback services. The sandbox test requires the real Linux namespace features. It checks that a bound file can be read, an unbound file cannot, and the isolated worker cannot reach a loopback listener.

```sh
cargo test --locked --offline
cargo test --locked --offline --manifest-path relay/Cargo.toml
cargo test --locked --offline --manifest-path slimproto-player/Cargo.toml
cargo build --locked --offline   # the ignored tests below run target/debug/trill as the worker
cargo test --locked --offline media_worker::tests::sandbox_isolation -- --ignored --exact
cargo build --locked --offline
cargo build --locked --offline --manifest-path relay/Cargo.toml
python3 scripts/security-smoke.py
python3 scripts/smoke-test.py --require-sandbox target/debug/trill
```

### Coverage-guided fuzzing

`python3 scripts/fuzz.py --seconds 60` runs both suites sequentially, with a time budget per suite excluding compilation. Use `--target server` or `--target player` to run just one. The runner uses stable Rust, Cargo's offline test profile, Python 3, Clang's Linux compiler-rt [libFuzzer](https://llvm.org/docs/LibFuzzer.html) archive and libstdc++. It instruments the Trill crates with LLVM coverage and comparison tracing. It does not rebuild every dependency with sanitizers. The compiler-rt build may warn that optional sanitizer callbacks are absent. This is not an AddressSanitizer run.

* The server suite covers SlimProto client and discovery parsing, Cast protobuf, podcast feeds, HLS timing, image headers, small image decoding, plugin track metadata, URL policy, Unicode artist credits, FLAC frame headers and tag probing. It also covers every parser in the audio worker: the WavPack and APE readers, Symphonia and rusty_aac decoding through each container, the ADTS and MP3 re-wrappers, MP4 edit lists, the plugin-song MP4 and Ogg Opus muxers and the WebM padding reader, seeded with small real files from `fuzz/seeds/server/`.
* The player suite checks that fragmented and coalesced SlimProto frames agree, validates stream destinations, and exercises HTTP framing and bounded PCM reads.
* Inputs are at most 4096 bytes, with a five-second per-input timeout. Each runner has a virtual-memory limit, RSS budget, lowered scheduling priority and an overall timeout. It uses synthetic seeds and small generated audio files, and no live network connections.
* Keep the generated corpora under `target/fuzz/{server,player}/corpus`. Each target writes `last.log` and any failure artifacts alongside the corpus. Save a failing input before rerunning. Copy it into the appropriate corpus to replay during initialization. Reduce it to a regression test before committing. Do not use private traffic or user files as seeds.
* For continuous coverage, run short jobs on changes and longer jobs on an isolated runner with persistent corpora and disk quotas. No recurring task or hosted CI is installed by this change. Exercise full codecs, native libraries, large inputs, and longer multi-client scenarios separately.
