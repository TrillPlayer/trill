# Docker on Linux

Releases after v0.1.3 use GitHub Container Registry. Set each image in
`.env` to the versioned name from the release notes. Use the prefixes
`ghcr.io/trillplayer/trill`, `ghcr.io/trillplayer/trill-relay` and
`ghcr.io/trillplayer/trill-player`. Docker selects amd64 or arm64. Private
packages require `docker login ghcr.io` with package read access.

The v0.1.3 downloads still use `docker load -i FILE` and local names such
as `trillplayer/trill:0.1.3`. Container smoke tests check binary startup.
Verify nested sandbox support separately on the target host.

Use three independently released images. Each Compose project runs on the machine that needs it. A desktop can run just the player. A relay on a VPS never needs access to the media or the home database. Local playback works without a relay.

| Image | Runtime and entrypoint | Host access |
|---|---|---|
| `trill` | Slim glibc Linux, `/usr/bin/trill`, CA certificates, timezone data and isolated FFmpeg support | Read-only music, optional audiobooks, one read-only config file and private writable state |
| `trill-relay` | Slim glibc Linux, `/usr/bin/trill-relay` | Dedicated read-only registration directory, TCP 7443 |
| `trill-player` | Slim glibc Linux, `/usr/bin/trill-player`, libpulse, libasound and ALSA configuration | One shared audio socket **or** a dedicated playback device. No incoming ports or media mounts |

## Try the smaller server image

From the repository root, build the **current checkout** with `packaging/build-debs.sh` after fetching the locked inputs. Then run

```sh
stage=$(mktemp -d)
dpkg-deb -x "packaging/out/trill_$(python3 packaging/version.py)_$(dpkg --print-architecture).deb" "$stage"
docker build --target trill-native -f packaging/docker/Dockerfile -t trillplayer/trill:native "$stage"
```

Use a separate test config and state directory. Replace the `ffmpeg = ...` line in the example configuration with `disable_ffmpeg = true`. Keep `require_ffmpeg_sandbox = true`. The smaller target installs standalone LAME and still requires nested user namespaces for isolated playback. See [supported formats and limitations](../../docs/media-security.md#experimental-playback-without-ffmpeg). The tagged release workflow continues to build the full image.

## Keeping personal files private

Keep the originals under their current owner. Grant a dedicated Trill identity access to just the selected trees, then bind-mount those trees read-only. This limits both accidental changes and the files a compromised service could read. Anything inside the selected trees remains readable, including hidden files. Exclude unrelated files and nested mounts. If even read access to originals is unacceptable, publish a separate curated copy or filesystem snapshot.

| Compose input | Container path | Access |
|---|---|---|
| `TRILL_CONFIG_DIR` | `/etc/trill/trill.toml` | Mount only the file. Keep agent tokens, build keys and SSH keys outside |
| `TRILL_MUSIC_DIR` | `/data/music` | Read and traverse |
| `TRILL_AUDIOBOOKS_DIR` | `/data/audiobooks` | Optional [overlay](audiobooks.yaml), read and traverse |
| `TRILL_DATA_DIR` | `/var/lib/trill` | Private local filesystem for SQLite, identity keys, caches, logs, plugins and backups |
| `TRILL_RELAY_CONFIG_DIR` | `/etc/trill-relay` | Only the relay's `servers` file, readable by the relay |

Use absolute existing paths. The [server example](server.yaml) sets native CLI arguments, so these override library and data paths in TOML. Adjust the internal paths when migrating a database containing different absolute paths. Keep the container timezone aligned with the household via `TRILL_TZ` for local schedules.

1. Prefer a [rootless engine](https://docs.docker.com/engine/security/rootless/) under a dedicated service account where client addresses and audio permissions work. Run each process as a different nonzero UID and GID, with no extra groups, all capabilities dropped, no new privileges and a read-only root filesystem. Never mount the Docker socket. Neither a root entrypoint nor a recursive ownership change is needed.
2. Determine the **host identity** mapped to the process. The examples use 65532 for Trill, 65531 for the relay and 65530 for the player. Confirm these are unassigned to unrelated users. On ordinary Docker without remapping the numbers match. With rootless Docker, UID 65532 usually maps to the first subordinate UID plus 65531. Check the actual UID and GID maps before granting access. [Docker explains the two mapping schemes](https://docs.docker.com/engine/security/rootless/uid-gid-mapping/).
3. Give the mapped Trill UID read access on files and read/search on directories. Prefer an existing dedicated read-only media group if it grants exactly that scope. Otherwise use named POSIX ACLs. On a new sample directory, with `reader` set to the verified host UID, the pattern is

   ```sh
   setfacl -m "u:$reader:r-x,d:u:$reader:r-x" "$sample_dir"
   setfacl -m "u:$reader:r--" "$sample_dir/existing.flac"
   ```

   Review effective rights with `getfacl` first. Apply directory rules to each existing directory and file rules to regular files only, without following links or crossing mounts. Save old ACLs before changes. [Default ACLs](https://man7.org/linux/man-pages/man5/acl.5.html) apply at creation and are limited by the creator's mode. Check files moved into the tree separately. [Mask recalculation](https://man7.org/linux/man-pages/man1/setfacl.1.html) can affect other entries. On a NAS, verify the exported permissions and identity mapping directly.
4. Make the **new state directory only** private to the mapped Trill user (0700). Use administrator-owned configuration files with dedicated group read access (0640) or equivalent ACLs, and remove other access. Never share writable state with another instance. Take encrypted off-host snapshots separately. In-container backups share the application's write access.
5. Validate that all bind sources exist, are the expected type and contain the expected library before starting a scan. Use a known marker for removable storage. Compose sets `create_host_path: false`, which cannot detect a missing disk behind an existing empty directory. Check [recursive read-only mounts](https://docs.docker.com/engine/storage/bind-mounts/) on the target kernel. Recreate the container after replacing a single-file bind by rename.

**Library feature trade-off.** The [example TOML](trill.toml) disables automatic intake. Scanning, streaming and database changes remain available. Choose database lyrics storage. Tag edits, folder artwork and lyrics writes, file removal, restores, intake and keeping plugin tracks in the originals require writes. Add a read-only library setting to hide or reject these operations before attempting them. For managed imports, give Trill a separate writable library with its inbox under that same mount for atomic renames. Plugin saves currently target the first music root. Verify intake per root before enabling it with mixed permissions. Never make the entire original collection writable to fix a failed import.

## Media isolation and image size

**Release blocker.** On the development host (Docker Engine 29.1.3, built-in seccomp and AppArmor), Bubblewrap 0.11.1 ran, but a disposable non-root, offline container using the namespace flags from [the launcher](../../src/media_worker.rs) failed to create a namespace. The test used a trivial payload. It did not exercise a full FFmpeg image or identify a single blocking policy. [Docker's default seccomp profile](https://docs.docker.com/engine/security/seccomp/) restricts mount and namespace operations.

Keep `require_ffmpeg_sandbox = true` for the existing launcher. Set an explicit FFmpeg path and verify the binary during the build. The server otherwise allows FFmpeg to be absent. The startup probe runs after `--check-config`. The supplied configuration is intended to fail closed on incompatible hosts. Do not use privileged mode, `SYS_ADMIN`, unconfined profiles or an automatic unsandboxed fallback.

**Recommended implementation for stock Docker.** Add a worker mode to the same `trill` image. This requires code changes. Keep the existing Bubblewrap backend for native installs. Run separate local and internet workers, each as an unprivileged process without any library, configuration, database, identity or audio mounts.

- Give each worker its own private Unix socket shared only with the server. Define a small set of allowed jobs. Pass already opened read-only file descriptors for seekable inputs, pipes for streams and a dedicated writable descriptor for a single output. Preserve seekability for MP4 and test FFmpeg descriptor support. Keep path selection and final publication in Trill.
- Use `network_mode: none` for local files and browser conversion. For internet jobs, enforce IPv4 and IPv6 egress filtering outside the container, including DNS, redirects, HLS playlists, keys and segments. Block loopback services, private ranges, link-local, metadata and management endpoints, with explicit exceptions for necessary DNS and approved media services. Docker bridge mode alone does not implement this policy.
- Retain per-job limits and cancellation, add aggregate memory, concurrency, PID and temporary storage bounds, and deny new work if the required worker is unavailable. Keep FFmpeg out of the server execution path in worker mode. Require the [media isolation tests](../../docs/media-security.md) to pass for each backend.

Start with [Debian slim and packaged FFmpeg](https://packages.debian.org/trixie/ffmpeg), `ca-certificates` and `tzdata`, using `--no-install-recommends`. The in-process launcher also needs `bubblewrap` and [`prlimit` from util-linux](https://packages.debian.org/trixie/amd64/util-linux/filelist). SQLite is bundled and Rust handles much of the decoding. No desktop, systemd, Node.js, Python, external SQLite server or assistant CLI is required for normal playback.

Measure the compressed and unpacked sizes by architecture. Compare the packaged baseline against an audio-focused FFmpeg build only after verifying browser playback, HTTPS and HLS, podcast seeking, MP3 via libmp3lame, AAC/ADTS, PCM, FLAC, Opus, WavPack, APE, speech filters, resampling and plugin remuxing with artwork. Preserve licensing information and a security rebuild path. Keep FFmpeg out of the relay and player.

## Desktop audio and dedicated players

Build `trill-player` from [slimproto-player](../../slimproto-player/src/bin/slimproto-player/main.rs) with `--features alsa` alongside the default Pulse feature. Install the resulting `slimproto-player` binary under the image's entrypoint name. One build supports both uses. The player has its own Symphonia decoders and accepts server-decoded PCM.

- **Shared desktop.** Use [player.yaml](player.yaml). PipeWire's Pulse service and PulseAudio both accept libpulse clients. Set `TRILL_PULSE_SOCKET` to the host's Pulse socket, normally `$XDG_RUNTIME_DIR/pulse/native`. The container sees only that socket. Leave `PULSE_SINK` unset to follow the desktop default, or supply a sink name. A direct socket bind may need recreation after an audio service restart.
- **Authority.** UID 65530 will need authorization on the host. Prefer a dedicated restricted endpoint with [PipeWire session-manager policy](https://pipewire.pages.freedesktop.org/pipewire/page_module_protocol_pulse.html). Verify it can play and cannot capture, monitor or control other clients. A read-only socket mount and sink selection do not restrict audio protocol commands. If the host cannot enforce this, the existing [desktop user service](../player/README) is simpler for a trusted client. A conventional desktop container can run as the desktop's nonzero mapped UID/GID if that broader audio access is acceptable. For PulseAudio installations requiring a [cookie](https://wiki.freedesktop.org/Software/PulseAudio/FAQ/), mount just that credential read-only and set `PULSE_COOKIE` to its container path. Keep anonymous access, host IPC, session D-Bus, the home directory and the full runtime directory out of the example.
- **Dedicated hardware.** Use [player-alsa.yaml](player-alsa.yaml) instead. Map only the selected playback PCM node, authorize the mapped UID on that node and choose the matching `TRILL_ALSA` value. Verify permissions survive reboot. Some drivers need the card's control node too. Add it only once demonstrated necessary. Avoid capture devices. Direct hardware access can compete with the desktop mixer.
- **Stable identity.** Set `TRILL_SERVER` explicitly and keep one unique `TRILL_PLAYER_MAC` per instance. Reuse the existing identity on migration. This is an application ID, requiring no network capabilities. Alternatively use `--id-file` with a tiny private persistent directory. Never depend on a container interface MAC. The player needs outbound access to its server's SlimProto and HTTP ports only. Test desktop mixing, sink changes, suspend, reconnect and actual group sync. The software clock test cannot establish audible timing.

## Connectivity

**Home server.** Start with a dedicated bridge and explicit player addresses. Bind TCP 9000 and 3483 to an assigned private `TRILL_LAN_IP`. Replace the example CIDR in [trill.toml](trill.toml). Keep Telnet 9090 unpublished and isolate the bridge from other containers. The process still listens internally. Filter published ports to trusted clients using [Docker-aware firewall rules](https://docs.docker.com/engine/network/packet-filtering-firewalls/). Verify real source addresses from two LAN clients. Some [rootless forwarding configurations](https://docs.docker.com/engine/security/rootless/troubleshoot/) lose this distinction, which matters for device rules and relay rate limits.

**Discovery.** The example omits broadcast discovery and Cast. Publishing UDP 3483 alone does not guarantee LAN broadcast or mDNS delivery. For hardware discovery, test a dedicated LAN address on a supported network driver or an explicitly approved Linux [host network](https://docs.docker.com/engine/network/drivers/host/) deployment. In host mode remove `ports`, firewall all listeners including TCP 9090, use the correct LAN address for `network.advertise`, and test UDP 3483 responses, Cast discovery and reachable audio URLs. Host networking also exposes host-local services to Trill. Keep the native installation if equivalent isolation or discovery cannot be achieved.

**Remote access.** Leave it disabled until the private route is verified. Follow the [relay transport guide](../relay/README). Keep the public app address in `remote.relay` and configure `remote.private_relay` for a supervised authenticated private route. In bridge mode, container loopback cannot reach the host's loopback SSH forward. Use a separate restricted tunnel service sharing Trill's network namespace, with the forward bound to loopback and a dedicated forwarding-only key. Only the tunnel service receives that key. Allow `127.77.0.0/16` in Trill's network list for paired remote connections. Confirm tunnel failure never falls back to direct registration.

**Relay host.** [relay.yaml](relay.yaml) publishes TCP 7443 on the assigned external IPv4 address and on relay-host loopback for the SSH destination. Use distinct addresses. Keep the registration token in the private TOML and the relay's `servers` file only. A directory bind allows atomic replacement of `servers`. Verify registration as a readiness condition because the current relay can listen with an unreadable or empty file. Coordinate token replacement at both ends and close previous connections. Test pairing, remote streaming, revocation and recovery on a disposable instance.

## Delivery order and checks

1. Build the relay first, then the player, then the server. Use multi-stage, digest-pinned Linux amd64 and arm64 builds with each crate's own `Cargo.lock` and `cargo build --release --locked`. Verify static linkage before using scratch. Use a small matching glibc runtime if needed. Copy only allowlisted inputs, including embedded web, branding, plugin and tour assets. Keep local binaries and build credentials out. [build.rs](../../build.rs) can embed provider keys in the binary. Build public releases without those keys. Include license files, source information, SBOMs, dependency and OS scans and signed digests.
2. Test each image with the actual restricted UID, filesystem and memory limits. Treat the example limits as starting values. Test missing files, a disconnected library, a full state disk, SIGTERM, restart and upgrades. Fail preflight on missing configuration or identity, unexpected writable mounts or unavailable media isolation. Suppress configuration dumps containing secrets. Before unattended operation, add bounded log rotation and supervisor restart policies after the preflight tests pass.
3. Test on synthetic media and an isolated database, with no household registration. Verify read-only scans, inherited file access, browser playback, streaming, backups and restore. Test the relay and player independently, then together. Check the [existing smoke suites](../../docs/media-security.md).
4. For a later authorized migration, schedule an idle window, take a consistent private snapshot of the data and config, and stop the old writer before final synchronization. Preserve the UUID, original media paths, `remote-cert.der`, `remote-key.pk8` and database. Migrate only required state. Verify identity, player mappings, progress, library counts and playback. Roll back by stopping the new instance and restoring the matching snapshot and previous service. Keep rotated credentials current. Never run two writers or two servers advertising the same identity.

### Validate the templates without starting services

Run in this directory. Keep per-host settings outside version control. The example addresses and identities are fictitious.

```sh
docker compose --env-file example.env -f server.yaml config --quiet
docker compose --env-file example.env -f server.yaml -f audiobooks.yaml config --quiet
docker compose --env-file example.env -f relay.yaml config --quiet
docker compose --env-file example.env -f player.yaml config --quiet
docker compose --env-file example.env -f player-alsa.yaml config --quiet
```

The design checks covered Compose rendering, Trill's configuration parser, relay unit tests and player tests with Pulse plus ALSA and ALSA alone. An offline disposable container with UID 65532, all capabilities dropped and a read-only root could read existing and newly created synthetic tracks, write private state and could not change the library. That test used the local engine without user remapping. Full image, rootless networking, desktop authorization, hardware and media isolation tests remain outstanding.
