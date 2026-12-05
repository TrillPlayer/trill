# Spotify for Trill

Install and enable Spotify from **Settings → Plugins**. A signed-in adult
can open **Spotify** in the Queue pane, select a Trill player, and paste a
Spotify link. Leave the link blank to play the paired Spotify session on the
selected player. A synced group receives a single shared audio stream.
Trill's transport controls operate Soloist during this session. Stop returns
the player to its previous queue.

**Discover from this queue** uses artists, genres and release years of local
music near the current track. With catalogue access configured, Trill shows
playable Spotify suggestions in the dialog. Otherwise, the dialog offers
search links that open in Spotify. Discovery uses the queue's music tags.

## Set up a local player

1. Generate a [Spotify Soloist API key](https://developer.spotify.com/dashboard/soloist)
   with your Premium account.
2. Get Soloist 1.4 or later from [Spotify's downloads page](https://developer.spotify.com/documentation/soloist/reference/downloads-and-updates).
   Put the executable in `~/bin/` for the user that runs Trill, install it on
   that service's `PATH`, or set `TRILL_SOLOIST_BINARY` to its absolute path.
   Soloist builds expire 90 days after their build date. Replace the binary
   before expiry and keep the existing Soloist data directory.
3. Save the key once using Soloist, as the user that runs Trill. This Bash
   example prompts without echoing the key or putting it in shell history.

   ```sh
   (umask 077; read -rs -p 'Soloist key: ' soloist_key; printf '\n'; printf '%s\n' "$soloist_key" | ~/bin/soloist setup-api-key)
   ```

4. Enable the Spotify plugin. Trill starts Soloist and chooses a loopback port
   automatically. The device advertises as **Trill Spotify**, using your
   server's configured name. If you have an existing session in the same
   Soloist data directory, Soloist reuses it. Otherwise, select the device
   once in the Spotify app on the same network.
5. Install `pactl` and `parec` on the Trill host and ensure its service user
   has access to PipeWire with PulseAudio compatibility, or PulseAudio.
   Managed Soloist plays into a dedicated sink. Trill sends that sink's audio
   to the selected player or group.

Trill stops managed Soloist when the plugin is disabled or removed, or when
the server shuts down. If Soloist exits unexpectedly, Trill retries with a
delay. If it was already enabled, Trill starts Soloist on the next server boot.
Only Soloist uses the saved key and Spotify session. The control port stays
on loopback because Soloist's local API has no built-in authentication.

Trill uses the service user's Soloist directory (`$XDG_DATA_HOME/soloist`, or
`~/.local/share/soloist`). If you set `TRILL_SOLOIST_DATA_DIR`, use the same
absolute directory with `soloist setup-api-key --data-dir`. If you already
run Soloist independently, set `TRILL_SOLOIST_PORT` to its loopback control
port to keep that arrangement.

## Search inside Trill

With the SpotOn pairing helper installed as `~/bin/spoton` on the server,
open **Settings → Plugins → Spotify → Pair for search**. Click **Start pairing**
and select **Trill Search Authorization** in the Spotify app's device picker.
Trill keeps this catalogue credential in its private data directory. The
existing Soloist pairing continues to handle audio for the Trill room or group.
Search shows Spotify tracks as they arrive. Account-paired search uses
Spotify's undocumented catalogue endpoints, which can change independently
of the public Web API. Set `TRILL_SPOTON_HELPER` to use a different executable path.

### Web API alternative

Sign in to the [Spotify Developer Dashboard](https://developer.spotify.com/dashboard)
with your Premium account and choose **Create app**. Name it **Trill**, choose
**Web API**, and enter `http://127.0.0.1:9000/callback` for the redirect URI.
Trill uses the client credentials flow, which does not call the redirect URI.
In the new app's **Settings**, copy the Client ID and reveal the Client Secret.

On the server, run the following as the user that runs Trill.

```sh
mkdir -p ~/.config/trill
(umask 077; nano ~/.config/trill/spotify.toml)
```

Fill in the two values and your two-letter market code. Keep this file private.

```toml
client_id = "your Spotify app client ID"
client_secret = "your Spotify app client secret"
market = "GB"
```

Set `TRILL_SPOTIFY_CATALOGUE_FILE` to use a different location. Reload the Trill
page after saving credentials. Search normally in Trill to fetch catalogue
matches as a separate section. Clicking a result starts a Spotify
session on the selected Trill player. Catalogue access uses the Web API app's
client credentials. Playback uses your existing Soloist key and Connect pairing.

## Build the guest

Run `./plugins/spotify/build.sh` with Rust's `wasm32-unknown-unknown` target
installed, then build Trill. The checked-in `spotify.wasm` is built from the
guest source here. The guest has no network or process imports.
