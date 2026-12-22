# Trill Player for Home Assistant OS

One local app supports amd64 and arm64 (called `aarch64` in Home Assistant).
It turns the HAOS host's audio outputs into independent Trill players.
For a dashboard controlling existing players, the
[Squeezebox integration](https://www.home-assistant.io/integrations/squeezebox/)
alone is enough.

## Repository installation

The app repository is [TrillPlayer/home-assistant-apps](https://github.com/TrillPlayer/home-assistant-apps).
Once published, add its URL under **Settings → Apps → Install app → Repositories**.
The repository ships compiled players and [distribution notices](THIRD-PARTY.md).
Since 0.1.5 the player decodes AAC-LC itself, and since 0.1.7 HE-AAC v1 and v2 too, like the phone and TV apps. See the [distribution review](../../docs/licensing/README.md).

To publish a release, bump `version` in `trill_player/config.yaml`, add a
`CHANGELOG.md` entry and [build the bundle](#build-the-bundle). Copy the
extracted `trill_player` directory over the one in the apps repository, update
`SHA256SUMS` for the files it lists, then commit, push and push a `vX.Y.Z` tag.
CI tests both architectures and creates the GitHub release. Installed apps
offer the update after **Check for updates** (`ha store reload` over SSH),
then **Update** (`ha apps update <slug> --backup`).

## Install a local build

1. Extract `trill-player-haos-VERSION.tar.gz` on your computer. Copy the whole
   extracted `trill_player` directory, including `bin`, into Home Assistant's
   `local_apps` share. On older installations the share may be called `addons`.
   Check that you have `/local_apps/trill_player/config.yaml`. The source
   directory in Git lacks the compiled players.
2. Go to **Settings → Apps → Install app**, open the top-right menu and
   choose **Check for updates**. Refresh and select **Local apps → Trill
   Player → Install**. [Home Assistant's local app guide](https://contributors.home-assistant.io/apps/first-app/)
   covers Samba and SSH access.
3. Choose an output and name, save, then start the app. See the
   [configuration guide](trill_player/DOCS.md) for discovery, a server override,
   multiple players and troubleshooting.

Supervisor builds a small runtime from the bundle. Installation needs access
to Docker Hub and the Debian package mirrors. No Git credentials or Rust
compiler are needed on HAOS. To update, back up app data, replace the local
app files with a newer version, check for updates and update in place.

## Build the bundle

Run these commands in the Trill checkout on Linux amd64 with Docker Buildx,
Bash, jq and Python 3 installed.

```sh
python3 packaging/haos/test_options.py
packaging/haos/package.sh
```

The script prints a SHA-256 checksum and writes the archive under
`packaging/out/`. It builds the locked Rust player twice, cross-compiling for
arm64. The app image selects one native binary and uses Debian's PulseAudio
client libraries. No FFmpeg, server or separate audio daemon ships in the app.
Bump `version` in `trill_player/config.yaml` for each update.

## Access and limitations

[Host networking and audio](https://contributors.home-assistant.io/apps/reference/configuration/)
allow LAN broadcast discovery and access to the shared PulseAudio service.
The server override disables discovery but retains host networking, including
reachability of host-local services. The audio permission is broader than
playback. Use a trusted LAN. The app's settings page is served only to Home Assistant's ingress proxy
(172.30.32.2), as a separate unprivileged user. The app publishes no other
service and mounts no library or host devices. Startup prepares storage
and opens the options file as root. Players run as UID 65530 with no extra
groups or capabilities. The app asks for Home Assistant API access to switch
the optional power entities; Supervisor's token reaches the players only when
one is set.

## Songboard dashboard

[TrillPlayer/ha-songboard](https://github.com/TrillPlayer/ha-songboard)
bundles the integration and card together. Use the Squeezebox media player
entity to follow any Trill player. It works independently of this HAOS app.
