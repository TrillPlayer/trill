# Trill security testing plan

A plan to run again and again. Each run picks a **tier**, works through it, and leaves a dated entry in the findings log at the bottom. It builds on what already exists: [the December audit](security-audit-2026-12.md), [media isolation](media-security.md), `scripts/fuzz.py` (libFuzzer on the real server and player code) and `scripts/security-smoke.py` (live binaries on loopback). Work in `/ned/projects/trill` on tank. Keep scratch and corpora under `target/` or `/steam/trill-caches`, never tank's RAM-backed `/tmp`.

## 1. Who we defend against

| Attacker | Reaches Trill through | Worst realistic outcome |
|---|---|---|
| Internet stranger | The relay's public port; any port-forwarded HTTP | Reaching the home server unpaired; exhausting home connections; relay crash |
| Device on the LAN | Slimproto (TCP/UDP 3483 by default), HTTP/JSON-RPC/Comet/Jive/Subsonic/mobile API, CLI port, AirPlay receiver, mDNS | Control without auth; admin actions; reading files; crashing the server |
| Signed-in non-admin or child account | Web UI and APIs | Admin settings, other users' data, parental limits bypassed |
| Hostile content | A file in the library or an upload, a radio stream, podcast feed, HLS playlist, artwork URL, plugin result | Memory corruption in a parser, sandbox escape, SSRF into the LAN, disk or RAM exhaustion |
| Hostile plugin | The wasmi runtime and its host calls | Escaping the plugin's limits, network or file access it wasn't given |

Escalation chains to keep in mind: **crafted file → decoder bug → worker → sandbox escape → server account → LAN**; **LAN device → unauthenticated control port → outbound fetch → SSRF**; **paired device → relay key confusion → another server**.

## 2. Attack surface map (refresh each run)

Re-derive this list at the start of every Tier 2 run, because new features add listeners. Cheap commands:

```
grep -rn "TcpListener::bind\|UdpSocket::bind\|\.route(\"" src relay/src | cut -c1-140
grep -rn "unsafe" --include=*.rs src relay/src slimproto-player/src
ss -tulpn | grep trill          # on tank, against the live service
```

As of 18 Dec 2026 the surface is:

* **Network listeners:** slimproto + discovery (`src/slimproto.rs`), HTTP and its APIs (`src/http.rs`, `src/http/*`, `cometd.rs`, `jive.rs`, `http/subsonic`), the CLI (`src/cli.rs`), the AirPlay receiver (`src/casting/aria.rs`, shairplay, cidermill RAOP-RSA), mDNS, the relay (`relay/src/main.rs`, internet-facing) and the home-to-relay link (`src/remote.rs`).
* **Parsers in the server process** (a crash here takes the whole server down): Slimproto frames, Lofty tag reading during scans, artwork decoding (`image`, `jpeg-decoder`), podcast/RSS/XML (`roxmltree`, `scraper`), HLS/PLS manifests, JSON from plugins and agents, TOML config, `cast::decode`.
* **Parsers in the sandboxed worker** (`trill --audio-job`, bwrap + prlimit): Symphonia, rusty_aac, wavicle, ape-decoder, libopus (C), and `lame` (C, separate sandbox).
* **Outbound fetchers** (SSRF risk): `outbound.rs`, `artfetch.rs`, `podcasts.rs`, `radio.rs`, `scrobble`, plugins, HLS segments.
* **Privileged features:** users and parental controls, `access.rs`/`security.rs`, agents (`agents.rs`), the medic terminal, backup/restore and library removal, settings writes to `trill.toml`, uploads (`intake`).

## 3. Tiers

### Tier 0: unattended, nightly (no Claude tokens)

Run from a systemd timer on tank; Claude only reads the one-line summary when something fails.

1. `cargo test --locked` for `trill`, `relay` and `slimproto-player`.
2. `cargo audit` and `cargo deny check advisories bans` (add a `deny.toml`; neither is set up yet). Flag any advisory on symphonia, lofty, image, rustls, ring, wasmi, tungstenite, hyper, shairplay, cidermill.
3. `scripts/fuzz.py --seconds 900` (both targets), keeping the corpus in `target/fuzz` between nights so coverage accumulates. Any new crash file is a failure.
4. Replay `fuzz/seeds/server/*` and every saved crash as regression inputs.
5. `scripts/security-smoke.py` against debug builds on loopback.
6. Write `PASS`/`FAIL` plus counts to `~/.local/share/trill/security/nightly-YYYY-MM-DD.log`.

### Tier 1: per release or after a risky change (~20 min, few tokens)

1. Tier 0 once by hand, reading the output.
2. **Sandbox is real**: on tank, confirm the log says "Media sandbox active", not "unavailable". Run the ignored sandbox test (`cargo test -- --ignored sandbox`). Check from inside a worker that it can't open `~/.config`, `trill.db`, the library outside the bound file, `127.0.0.1`, the LAN, or write anywhere. Check that a sandbox failure refuses the job rather than falling back to unsandboxed, wherever config says the sandbox is required.
3. **Exposure check**: `ss -tulpn` on tank; every Trill port is on the expected interface, and nothing new is listening.
4. **Auth matrix** (section 5) for any endpoint the change touched.
5. **Diff review**: run `/security-review` on the release diff, if tokens allow.

### Tier 2: rotating deep dive (one area per session)

Take the next area in the rotation below, spend the session on it, and record coverage. Rotation: A codecs → B server-side parsers → C relay → D LAN protocols → E web and auth → F outbound/SSRF → G plugins and agents → H resource exhaustion → back to A.

## 4. Area cards

### A. Codecs and the worker (overflow → escalation)

* Grow the worker target (`fuzz/server.rs` selector 7) with one seed per container and codec: FLAC, MP3, AAC ADTS, HE-AAC, M4A (plain, fragmented), ALAC, Ogg Vorbis, Opus, WebM/MKV, WAV/AIFF/RF64, WavPack, APE. Add the real edge cases: zero-length frames, huge sample counts, sample rates of 0 or 2^32−1, channel counts above 8, seek tables that point past the end, `esds` without a decoder config.
* Fuzz the **encode path** too: decoded PCM into rubato, the DSP stage, flacenc, the rusty_aac encoder, the MP4→ADTS unwrap and the Ogg Opus rewrap, with hostile sample rates and lengths.
* **C code under ASan**: build a separate fuzz harness for libopus (through opusic-sys) with `-Zsanitizer=address` on nightly, and run `lame` against fuzzed PCM and WAV headers under ASan or Valgrind. These are the only places a memory overflow is likely, so they get the most time.
* **Unsafe in dependencies**: `cargo geiger` on the worker's crates. Any decoder with `unsafe` gets a targeted fuzz run.
* **Escalation drill**: assume the worker is fully compromised. Replace it with a hostile stand-in (as the existing Python sandbox test does) that tries to read `/proc/1/environ`, the server's sockets and `trill.db`, open a socket, `ptrace`, fork-bomb, fill the disk and write past its output size. Every attempt must fail or be bounded by prlimit.
* Check the invariant that **the server process parses no audio**: grep for Symphonia and decoder use outside `media_worker.rs` and the worker entry point.

### B. Parsers in the server process

These need the most care, because a panic here aborts the whole server (`panic = "abort"`).
* Lofty: fuzz with ID3v2 (huge frame sizes, unsynchronisation, compressed frames), Vorbis comments, MP4 `ilst`, APE tags, embedded pictures of declared size 4 GB. Check that scanning a crafted file can't stall or OOM the scanner.
* Artwork: decompression bombs (a PNG declaring 60000×60000, a progressive JPEG) must be refused before allocation. Check that `artfetch::dimensions` gates every decode path, including uploads and folder art.
* XML/RSS/HTML: billion-laughs-style nesting, very deep nesting, huge attribute values, encoding tricks.
* Slimproto: fuzz with a stateful sequence of frames (HELO, then STAT, then garbage), not single frames only.
* Look for `unwrap()`, slicing (`[a..b]`) and arithmetic on lengths that come from input: `grep -n "\[.*\.\..*\]" src/**/*.rs`, then read only the parser files.

### C. Relay (internet-facing)

* Fuzz the greeting line parser and the `KEYS` message; add a relay fuzz target.
* Replay: an identical proof used twice, proofs at time ±skew boundaries, a nonce reused after restart.
* Key confusion: device keys from server A must never open server B; a `TRILL-SPARE` with a wrong token; a home connection that a second home supersedes.
* Exhaustion: thousands of half-open connections, slow-loris greetings, a client that never sends a newline, spare pool drain. The relay must cap per-IP and total connections and time out greetings.
* Silence: an unpaired client must get no response that distinguishes "server exists" from "doesn't".
* Run the existing TLS checks in `security-smoke.py` with the relay on a non-loopback interface.

### D. LAN protocols

* Slimproto, CLI and JSON-RPC: what can an unauthenticated LAN device do? List every command reachable without a token and decide whether each is acceptable (play/pause probably is; settings, file paths, user data and outbound fetches aren't).
* CLI port: command injection through escaped parameters, very long lines, binary data, thousands of connections.
* AirPlay receiver: fuzz RTSP and the RAOP RSA handshake, ALAC/AAC frames from a sender, pairing state. This is third-party code taking input from any LAN device.
* Discovery and mDNS: spoofed replies, amplification (does a small UDP packet get a large reply?).

### E. Web, APIs and authorisation

* Build an **auth matrix** once, then re-run it: rows are routes (from the `.route(` grep), columns are anonymous, LAN anonymous, child, non-admin, admin, paired device, agent token. Script it in `security-smoke.py` so it's tier 0 from then on.
* Path traversal on every route that takes a file, track id, artwork name or backup name (`..`, encoded `%2e%2e`, absolute paths, symlinks in the library).
* CSRF and cross-origin: state-changing GETs, CORS headers, the WebSocket origin check, cookies' `SameSite`.
* XSS: tags, playlist names, podcast titles and plugin metadata shown in the web UI and the Android app's bundled copy.
* Settings writes to `trill.toml`: can a user inject TOML keys or newlines? Can a non-admin change any setting?
* Subsonic: token and salt handling, password storage, user enumeration.
* Uploads: size limits, zip or archive handling, file names.

### F. Outbound fetches and SSRF

* For every fetcher, try: `http://127.0.0.1`, `http://[::1]`, `http://10.10.0.1`, `169.254.169.254`, decimal and octal IPs, IPv4-mapped IPv6, a DNS name that resolves to a private address, redirects from public to private, and DNS rebinding (resolves public first, private second).
* Credentials in URLs, `file:`, `data:` and other schemes (the fuzz target already asserts http/https only for `outbound::url`).
* Size and time limits on every response (manifest 512 KiB and segment 8 MiB are documented; confirm podcast, artwork, scrobble and plugin fetches have them too).

### G. Plugins and agents

* wasmi: fuel/step limits, memory limits, host functions that take guest pointers and lengths (check every bounds check), what network and file access a plugin can request.
* Malformed plugin results (`plugins::tracks::Meta`) are already fuzzed. Add hostile URLs and giant arrays.
* Agents and the medic terminal: who can reach them, file permission checks (`agents.rs` checks mode and owner), and what commands they can run.

### H. Resource exhaustion

* A library with a million files, deep directories, symlink loops and huge file names.
* Thousands of queued items, huge playlists, huge JSON-RPC batches.
* Watch RSS and file descriptors while fuzzing (`-rss_limit_mb=768` today) and while running the smoke tests.

## 5. Handling a finding

1. Minimise it (`-minimize_crash=1` for fuzz crashes) and save the input to `fuzz/seeds/server/regression-<name>.bin` so every later run replays it.
2. Rate it by the table in section 1: who can trigger it and what it reaches. A panic in the worker is low (that worker ends); a panic in the server process is medium (remote DoS); anything reaching memory corruption, file access, auth bypass or the LAN is high.
3. Fix, add a test, and update `docs/media-security.md` or the audit doc when behaviour changes.
4. For a bug in a dependency, report it upstream and note it in the log.

## 6. Running it cheaply

* Tier 0 runs without Claude. Set it up once (a systemd user timer on tank) and only look when it fails.
* A Tier 2 session reads only this file, the last log entry and the files for its one area. It doesn't re-read the whole codebase.
* Fuzzing time is free; Claude time isn't. Spend the tokens writing new seeds and harnesses, then let the fuzzer run overnight.

## Findings log

| Date | Tier/area | What ran | Result | Follow-up |
|---|---|---|---|---|
| 2026-12-11/12 | Audit | Source review, fuzz 637k server / 4.4M player execs | Scanner panic on Unicode credits (fixed) | See audit doc |
| 2026-12-13 | A | Worker fuzzing after FFmpeg removal | Symphonia MP4 `esds` panic (worker only) | Upstream report? |
| 2026-12-18 | Plan | This plan written | — | Set up tier 0 timer; add `deny.toml`; build auth matrix; next tier 2 area: A |
| 2026-12-19 | Tier 1 + static analysis + A (escape drill) | cargo audit (trill, relay, player), clippy correctness/suspicious and input unwraps, semgrep (p/rust, javascript, xss, secrets, python), npm audit (docs), security-smoke.py, sandbox test, worker escape drill, fuzz 939k server / 47.6M player execs | Worker had no process cap (fork bomb): fixed with `prlimit --nproc=32` inside the sandbox. `javascript:` links from guides could run in the UI: fixed in `h()` and with a `script-src 'self'` CSP. lofty 0.22.4 APE subtract overflow (`ape/read.rs:138`, debug builds only; release wraps, no crash; still in 0.26). Advisories not exploitable here: rsa Marvin and curve25519 AVX-512 (shairplay), heapless 0.8 (flacenc uses only `Vec`). Smoke test updated for relay sessions. | Set `require_media_sandbox = true` on tank; report the lofty overflow upstream; slimproto-player is missing from `git archive`, so fuzz it from the checkout; tier 0 timer, `deny.toml` (cargo-deny not installed), auth matrix, ASan for libopus/lame |
