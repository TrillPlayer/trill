---
title: Start the Linux server
description: Install the server on amd64 or arm64 and play a track in the browser.
---

Run Trill on the machine that can read your music. One server can serve all your rooms.

## Install

Download the server package from [Trill releases](https://github.com/TrillPlayer/trill/releases).
Choose **amd64** for a typical Intel or AMD PC, or **arm64** for a 64-bit ARM machine.
The examples below use Ubuntu 24.04 and Trill 0.1.3.

```sh
sudo apt install ./trill_0.1.3_$(dpkg --print-architecture).deb ffmpeg
trill --music "$HOME/Music"
```

Run the second command as yourself. The package leaves startup and library selection to you.
To try the archive instead, unpack the matching `trill-0.1.3-linux-*.tar.gz`
into an empty directory and run `./trill --music "$HOME/Music"`.
From the next release, each archive includes the server, player and relay.
For an isolated library mount see [Containers](/docs/containers/).

## Play something

Open [localhost:9000](http://localhost:9000) on the server. On another device,
replace localhost with the server's LAN name or IP address. Choose **This browser**
from the player picker, open an album and press play. Leave the server running.

![Trill showing albums on the Music page](../../assets/library.webp)

## Keep your settings

The default configuration lives in `~/.config/trill/trill.toml` and state in
`~/.local/share/trill`. Back up both before moving to another machine.
Preserve the server UUID so controllers recognise it. Run `trill --check-config`
to validate settings. Keep the web and player ports on a trusted network.

Admins can change the library folders, incoming folders, caches and explicit
words in **Settings → Library**. Trill saves them into `trill.toml` itself,
keeping your comments, and keeps the previous file beside it as
`trill.toml.bak-<time>`. A setting given on the command line, such as
`--music`, shows there read-only. Most library settings take effect when Trill
restarts: **Restart now** waits until no bedtime story is playing, then
restarts and players carry on where they were.
