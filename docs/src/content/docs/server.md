---
title: Start the Linux server
description: Install the server on amd64 or arm64 and play a track in the browser.
---

Run Trill on the machine that can read your music. One server can serve all your players.

## Install

Download the server package from [Trill releases](https://github.com/TrillPlayer/trill/releases).
Choose **amd64** for a typical Intel or AMD PC, or **arm64** for a 64-bit ARM machine.
The examples below use Ubuntu 24.04 and Trill 0.1.7.

```sh
sudo apt install ./trill_0.1.7_$(dpkg --print-architecture).deb
trill --music "$HOME/Music"
```

Run the second command as yourself. The package leaves startup and library selection to you.
To try the archive instead, unpack the matching `trill-0.1.7-linux-*.tar.gz`
into an empty directory and run `./trill --music "$HOME/Music"`.
Each archive includes the server, player and relay.
For an isolated library mount see [Containers](/docs/containers/).

## Set it up in the browser

Start Trill without `--music` and open [localhost:9000](http://localhost:9000).
A new server opens a setup wizard: name the server, add yourself as the first
admin with a PIN, and choose your music and audiobook folders with the folder
picker. Trill saves them into `trill.toml` and restarts itself to start reading
them. Folders given with `--music` or `--audiobooks` show in the wizard but
aren't changed there. You can skip the rest of the wizard once you've added
yourself, and change everything later in **Settings**.

## Move from Lyrion

Choose **Move from Lyrion** on the wizard's first page to bring over a Lyrion
(or Logitech Media Server) install. Trill reads either:

- **Lyrion's files**, its `prefs` folder holding `server.prefs`. Trill looks in
  the usual places and offers what it finds. For a Docker install, give the
  folder mounted at `/config`; Trill reads the compose file beside it
  (`docker-compose.yml`, `compose.yaml` or `lms.yaml`) to turn the paths Lyrion
  saw inside the container into real ones.
- **A running Lyrion**, by its address, such as `192.168.1.5` or
  `lyrion.local:9000`. Use this when Lyrion is on another computer. It can't
  share last-played dates or player presets.

You choose what comes over:

- **Lyrion's server identity**, so Squeezebox Radios, Touches, Booms and
  Controllers treat Trill as the server they already know. It's saved as `uuid`
  in `trill.toml`.
- **Players**: names, volumes, sync groups and what was in each queue. Players
  that Lyrion's UPnP, AirPlay and Chromecast bridge plugins made up start
  unticked, because Trill finds those devices itself. A player already
  connected to Trill only takes its Lyrion name.
- **Favourites and presets.** BBC stations become Trill's BBC stations; streams
  from services Trill doesn't have are left out and counted. A preset several
  players share becomes everyone's favourite; one player's own stays theirs.
- **Saved playlists**, which become yours.
- **Play counts, ratings and last-played dates.** These only fill gaps, so
  running the import again never counts a play twice. Ratings saved as 1 to 5
  stars become Trill's 0 to 100.

Lyrion's folders are filled in on the library page. Check each one: a folder
Lyrion knew by another path shows where Lyrion had it, so you can say where it
is on this computer. Only tracks inside the folders you keep are brought over.

Some steps happen outside Trill. The wizard lists them before you start and
again at the end:

1. Stop Lyrion and turn off its automatic start (`docker stop` and drop its
   restart policy, or `sudo systemctl disable --now lyrionmusicserver`). Two
   servers answering at once confuse players. If Lyrion ran on the same
   computer, Trill needs ports 9000, 3483 and 9090 to itself.
2. Squeezebox hardware finds a server by itself, but squeezelite (`-s`),
   piCorePlayer and control apps such as Material or iPeng may have Lyrion's
   address saved. Give them Trill's address, or give Trill's computer Lyrion's
   old address.
3. A Squeezebox Radio or Touch may need turning off and on again to find Trill
   under Lyrion's identity.

## Play something

Open [localhost:9000](http://localhost:9000) on the server. On another device,
replace localhost with the server's LAN name or IP address. Choose **This browser**
from the player picker, open an album and press play. Leave the server running.
Stuck for something to play? **Random** under Music in the sidebar (in the
menu on a phone) opens a wall of random albums; drag it, or scroll with the
wheel or trackpad, which follows the grid's tilt. The DJ panel has a
**Random albums** button too.

The **DJ** button in the header, beside search, lights up when DJ mode is on
for the queue. Tap it to see what steers the DJ's next songs and correct it:
see [Your preferences](/docs/preferences/#steering-the-dj).

Search in the header finds artists, albums, songs and audiobooks, and forgives
small typos. Put words in "double quotes" to match that exact phrase, with no
spelling correction.

Type **best of** to play a mix of the best-known songs by an artist, in a genre
or from a year or decade. Trill offers mixes as you type: "best of que" finds
Queen, and "best of 90s" finds the 1990s, then genres within them. You can
combine them, as in "best of 80s rock" or "best of Queen 1980s". Select a mix to
play it, or press Enter to move to the first one and Enter again to play.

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

### Keep playing through restarts

On Linux, run the streamer beside Trill so that restarting or updating the
server doesn't interrupt what is playing. Install
`contrib/trill-streamer.service` next to `trill.service`, start it, then set
`enabled = true` in the `[streamer]` section of `trill.toml` and restart Trill
once (that restart interrupts playback). From then on players connect to the
streamer, which also serves their audio on port 9001, and the server carries
on with whatever is playing when it comes back. Radio and other internet
streams, casting inputs, and players reached away from home still pause for a
restart. **Settings → Library** shows whether the streamer is connected.

**Settings → Agent** sets up the agent behind the **Ask** button: whether it
runs with an agent installed on this computer (Claude Code, Codex or the
GitHub Copilot CLI, each with its own sign-in), the Claude API, or not at
all, plus its model, effort and command. These are saved into
`[assistant]` in `trill.toml` in the same way and take effect when Trill
restarts. A Claude API key pasted there is saved in `anthropic-key` beside
`trill.toml`, readable only by Trill's user, and is never shown again; a new
key in that file is used straight away.
