# Trill Player for Home Assistant OS

One local app supports amd64 and arm64 (called `aarch64` in Home Assistant).
It turns the HAOS host's audio outputs into independent Trill players.
For a dashboard controlling existing players, the
[Squeezebox integration](https://www.home-assistant.io/integrations/squeezebox/)
alone is enough.

## Install privately

1. Extract `trill-player-haos-0.1.0.tar.gz` on your computer. Copy the whole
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
   multiple rooms and troubleshooting.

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
playback. Use a trusted LAN. The app publishes no service, requests no HA API
permissions and mounts no library or host devices. Startup prepares storage
and opens the options file as root. Players run as UID 65530 with no extra
groups, capabilities or inherited Supervisor credentials.

## Proposed Songboard dashboard

A read-only integration and a [custom dashboard card](https://developers.home-assistant.io/docs/frontend/custom-ui/custom-card/)
could follow any existing Trill player, including a radio in another room.
Keep transport and grouping on the existing Squeezebox entities.

- Resolve a permitted player on the configured Trill server. Share one
  [board event stream](../../src/board.rs) per watched player. Fetch timed
  lyrics when the song key changes and discard stale responses.
- Deliver updates through authenticated HA WebSockets. Advance lines on the
  display between position updates and resync on pause, seek and reconnect.
  Avoid sending every lyric line or position tick through HA's recorder.
- Highlight the current line with the previous and next lines for context.
  Offer a timing adjustment per display and dim the screen at night.
  Fall back to artwork, station or chapter information when lyrics are absent.
