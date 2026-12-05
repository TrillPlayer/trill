# Trill plugins

Open **Settings → Plugins** to browse the bundled catalogue. Installing a
package makes it available to configure. Enabling it requires an administrator
to grant the permissions listed by that package. Disabling or removing it
revokes those permissions. Its preferences and saved media references are
kept for a later reinstall.

The catalogue ships with the server. Each provider's manifest declares its
supported API version, navigation, permissions, and allowed HTTPS hosts.
WebAssembly guests have bounded memory and execution fuel. Trill provides no
WASI imports. The guest can make limited HTTP GET requests through the Trill
broker, which checks the active grant, hosts, DNS addresses, and redirects.
The separate media permission lets Trill use approved stream and artwork
addresses. The host owns player commands, parental checks and configuration.

## Radio providers

A provider can declare `navigation.live`, `navigation.recorded`, or both.
Live providers supply `stations` and `resolve` operations and a stable
`source_prefix`. Stations can supply a `default` flag. Listeners can choose
their own stations, or follow the provider defaults and administrator selection.
These choices are per listener and provider and do not change station favourites.

Recorded providers supply `browse` shelves and `search` results with programme
IDs, titles and artwork. The `episodes` operation returns a show's episodes
with approved stream URLs. The optional `programme_art` operation supplies
artwork when a feed or episode lacks it. Providers can mark shows and episodes
explicit so the host can filter them and enforce rules on playback.

## BBC Sounds

[BBC Sounds](bbc/) is the first bundled provider. The plugin owns the station
and programme queries, feed parsing, stream selection, and broadcast metadata.
Trill renders its catalogue in the browser and existing Squeezebox menus.
BBC Sounds appears under both **Radio → Live** and **Radio → Recorded**.

BBC programme pages include catch-up episodes, and station cards open
the available past schedules. Subscribe to a programme to keep it on your
**Radio** overview alongside your stations and listening progress. The BBC
Sounds tab opens with the server's station selection, which starts with Radios
1 through 6. Administrators can connect a BBC
account in **Configure → BBC sign-in** using their BBC email and password.
Trill keeps the BBC session to renew access and discards the password after
sign-in. Availability follows the BBC catalogue and account session.
BBC's published programme warnings are treated as content advisories by
the recorded-programme rules. Live radio has its own separate access setting.

An upgrade from a pre-plugin Trill keeps BBC available and carries over
hidden stations and the radio timing adjustment. An empty data directory
starts with BBC available in the Marketplace. Previously saved BBC station
links resolve through the plugin whenever it is enabled.

The checked-in Wasm lets the server build with its normal Rust toolchain. To
edit the provider, install the WebAssembly Rust target and rebuild it from
the source and lockfile in this directory.

```sh
rustup target add wasm32-unknown-unknown
./plugins/bbc/build.sh
cargo build --release --locked
```

## Apple Podcasts

[Apple Podcasts](apple-podcasts/) appears under **Radio → Recorded**.
The guest fetches Apple directory search results, charts, and show ratings
using the configured storefront. Trill keeps RSS feed parsing, subscriptions,
favourites, listening progress, and playback in the host. Existing podcasts
and queue entries retain their IDs. The provider starts enabled to preserve
the built-in directory behaviour on upgrade.

Rebuild the guest with `./plugins/apple-podcasts/build.sh`.

## Spotify

[Spotify](spotify/) uses a Wasm guest for link handling, playback metadata and
queue-based discovery. The host can start and control a locally installed
Spotify Soloist process when the plugin is enabled.
