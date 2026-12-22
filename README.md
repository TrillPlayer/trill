<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="branding/dark/logo-horizontal-transparent.png">
    <img src="branding/light/logo-horizontal-transparent.png" alt="Trill" width="310">
  </picture>
</h1>

<p align="center">
  <strong>Side B in the kitchen. One more chapter upstairs.</strong><br>
  A self-hosted music and audiobook server for the whole house, written in Rust.
</p>

<p align="center">
  <a href="https://github.com/TrillPlayer/trill/releases">Downloads</a> ·
  <a href="docs/src/content/docs/releases.md">What's new</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="docs/README.md">Guides</a> ·
  <a href="DEVELOPING.md">Developing</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/src/assets/night.webp">
  <img src="docs/src/assets/library.webp" alt="Browse your albums and recently played music in Trill" width="100%">
</picture>

Trill serves your music and audiobooks from a Linux machine at home.
Play through a browser, an Android phone or TV, or the Squeezeboxes you
already own. Group them for multi-room audio on album night, with a phone or
a portable Squeezebox Radio joining in wherever you carry it, and let everyone
pick up their own bedtime story the next day.

Each listener can [scrobble their music](docs/src/content/docs/preferences.md#scrobbling)
to Last.fm, Libre.fm, ListenBrainz or a self-hosted server such as Maloja.
A song playing on three synced players counts once.

## Quick start

Download a [testing release](https://github.com/TrillPlayer/trill/releases).
Start the server once, then connect as many players as you like.

### 1. Linux and the web

On Ubuntu 24.04, download the server deb for your CPU. From that folder run

```sh
sudo apt install ./trill_0.1.7_$(dpkg --print-architecture).deb
trill --music "$HOME/Music"
```

Open [localhost:9000](http://localhost:9000) and choose **This browser**.
Started without `--music`, a new server opens a setup wizard that asks for
your folders and can bring everything over from Lyrion.
Admins can use [Medic](docs/medic.md) to file incoming music, preview tag repairs and analyse tracks for DJ.

Add `--audiobooks "$HOME/Audiobooks"` for a separate book library.
[Linux guide](docs/src/content/docs/server.md) · [Docker](docs/src/content/docs/containers.md)

### 2. Android phones

Install the APK (`trill-vX.Y.Z-android.apk`) on an ARM phone running Android 9 or later. Open Trill,
choose your server on Wi-Fi and select the phone to play locally. Pick a
different player to use the phone as a remote. [Phone guide](docs/src/content/docs/android.md)

### 3. Android TV

Install the **same APK** on the TV. Launch Trill from the TV home screen,
choose **Browse**, then use the D-pad to put an album on. Return to the
playback controls to follow the lyrics. [TV guide](docs/src/content/docs/tv.md)

| On the phone | In the living room |
|:---:|:---:|
| <img src="docs/src/assets/phone.webp" alt="Phone playback controls" width="185"> | <img src="docs/src/assets/tv.webp" alt="TV playback and synchronised lyrics" width="640"> |

Tagged debug builds after v0.1.3 share a test signature. Older builds may need a fresh install.
The previous standalone TV app keeps its own settings.

[Add a player](docs/src/content/docs/rooms.md) ·
[OpenSubsonic](docs/src/content/docs/opensubsonic.md) ·
[Home Assistant](docs/src/content/docs/home-assistant.md) ·
[Books at bedtime](docs/src/content/docs/books.md) ·
[Troubleshooting](docs/src/content/docs/troubleshooting.md)

## Licence

Trill is free software under the [GPL, version 3 or later](LICENSE). Some parts
have [other free licences](LICENSING.md).
