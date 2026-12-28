# Trill for Android

Trill for Android plays a Trill library at home and keeps selected music
and audiobooks on the phone for offline listening. At home the native
libtrill player can join compatible Squeezebox and Trill sync groups. The
app can also control another player while showing its media controls.

The phone and Android TV now share one application ID, `com.trillplayer.android`.
Use CMake, Ninja, Git, Python 3.11+, the pinned projectM checkout and both Rust targets.
Initialise the player submodule at the Trill root first. See [native notices](NOTICES.md).
The TV launcher opens the native D-pad interface.

## Requirements

- Android 9 or newer on an ARM64 or ARMv7 phone or TV.
- JDK 21, Android SDK platform 37 and Android NDK r27c.
- Rust through rustup (`rust-player/rust-toolchain.toml` picks the version) and a Linux x86-64 build host.

Set `JAVA_HOME`, `ANDROID_HOME` and `ANDROID_NDK_HOME` to the respective
installations. The NDK can also live in `.tooling/android-ndk-r27c`.

```sh
./scripts/prepare-projectm.sh
./gradlew :app:assemblePlayDebug
```

The app ID is `com.trillplayer.android`. Gradle signs
`app/build/outputs/apk/play/debug/app-play-debug.apk` with your local debug key.
Use that APK only for your own development installs signed with that key.
Updating a Trill release requires the matching Trill signature.
For household devices, follow the [signed update procedure](AGENTS.md#updating-the-users-phone-or-tv).
Run `android/scripts/push.sh phone` from the repository root to discover
the paired phone and install an update. Use `--check phone` to verify the
connection and installed certificate without building or installing.

Both debug and release builds discover servers on local Wi-Fi and Ethernet.
Use HTTP only on a trusted network. Anyone who can intercept the connection
can read PINs, session cookies and pairing credentials. If your server supports
HTTPS, enter its full `https://` address.
Gradle packages the shared Trill browser UI, artwork, and playback engine
alongside the Android-specific networking, media and downloads code.

## The two versions

| Version | Google Cast | Where it goes |
| --- | --- | --- |
| `play` | Chromecast can open the TV app | Google Play, GitHub |
| `foss` | Left out, since Google's library is proprietary. Chromecast uses Trill's web receiver | F-Droid, GitHub |

Everything else is shared. The Cast code is `TvCast.kt` in
`android-tv/app/src/play`. If its functions change, change the stub in
`android-tv/app/src/foss` to match. Both have the same app ID and signing
key, so either can update the other.

## Listen and download

Open Trill on your home network, select the discovered server or enter its
address, and choose a listener. A bare address uses HTTP on port 9000.
Select **This phone** to listen locally, or use the player menu to
join an existing player. Local listening uses Android media volume.

Use **Download** on an album or book page. Open **Downloads** in the player
menu for offline playback and the option to keep the current audiobook
downloaded. Progress reconciles when the phone reconnects. Away from the
server, the library shows downloaded media.

When **This phone** plays something it has downloaded, it plays its own copy
instead of streaming it, at home or through the relay. Trill still runs the
queue and the controls, but nothing is streamed, the phone reports only every
five seconds, and the track keeps playing if the connection drops. Trill
streams as usual when the phone is synced with other players, when the
player's sound settings (speech softening, balance) need processing, or when
the download is older than the file on the server.

A VPN route to the server needs TCP 9000 for app requests and TCP 3483 for
live playback. Trill also needs to allow the address it sees from the VPN.
Discovery uses the LAN.

## Battery use

- The player sleeps between writes to the audio device, and for longer when
  nothing plays. Trill's commands wake it at once (`Output::slack` in the
  player engine).
- A phone playing by itself uses Android's power-saving audio output, with a
  second of sound in hand, and the player wakes about four times a second.
  In a group it uses the prompt output, which keeps time closely. It changes
  over as it joins, and about five to ten seconds after it leaves, with a gap
  of around a tenth of a second when joining and up to a third of a second
  when leaving. If a phone can't open the power-saving output, or it stops
  twice, the player keeps to the prompt one until it is restarted.
- Playing by itself, the phone reports to Trill every five seconds, not every
  second (`SlowStatus=1` in its greeting), and at once when something changes.
  Trill works out the position in between.
- Pausing holds the phone's audio output, and it closes a few seconds after
  the queue ends. An output left running keeps the phone awake.
- The app asks Trill for the player's status when the player hears from
  Trill, not on a timer. A slower check covers what the player isn't told,
  such as a radio station's next song: every 5 seconds with the screen on, and
  15 seconds (playing) or a minute (not playing) with it off. Another player
  shown on the lock screen is checked every second with the screen on and
  every 10 seconds with it off.
- The web page drops its live connection and timers while out of sight.
- With the page in sight, the progress bar moves a screen pixel at a time
  (`runFill` in `web/app.js`), a few times a second for most songs. Don't
  animate it with CSS: that redraws the screen 60 times a second.
- A change to one label shouldn't restyle the page. Don't end a `:has()` rule
  in `*` or a bare tag such as `button`: the browser then restyles every
  element that could match whenever anything changes, even the clock, and the
  album list has thousands.
- Off-screen albums are skipped in blocks (`coverBlocks` in `web/app.js`). Don't
  put `content-visibility: auto` on each cover: the browser then checks every
  one of them for every frame while scrolling.

About ten minutes after a pause, Android stops the app and the phone goes
offline in Trill until the app is opened again. A paused phone with its screen
off may now sleep, and go offline, sooner.

The audio output has tests that play silence on a real phone. Build them with
`cargo test --no-run --target aarch64-linux-android` in `rust-player`, with the
NDK's clang as the linker, then push the test program to `/data/local/tmp` and
run it with `--nocapture a_phone`.

To see what the app used, read `adb shell dumpsys batterystats --charged
com.trillplayer.android` before the phone reaches a full charge.

### Profiling the screens

`android/scripts/profile-ui.mjs` measures what the screens cost without a
phone. It starts an Android emulator and a temporary Trill with 1,800 made-up
albums, then reports processor time, frames and style work for Now Playing, the
album list (still and scrolling), lyrics and paused. It needs Node 22, ffmpeg,
KVM, a release build of Trill, a debug build of `slimproto-player` and of the
app, and an SDK in `ANDROID_HOME` with the emulator and an AVD called
`trill-profile` (or `--avd`). Use a recent system image, so the WebView is
close to a phone's.

```bash
android/scripts/profile-ui.mjs --screens now,albums --seconds 20
```

To compare versions, put each one's `app.js` and `app.css` in a folder and pass
`--web FOLDER` for each. That repackages the APK, so it also needs the SDK's
build-tools (`TRILL_BUILD_TOOLS`). Libraries and logs go in
`TRILL_PROFILE_CACHE`, or `~/.cache/trill/profile`.

`--views all` goes through every view in the app instead, with something to show
on each: books, classical music, radio, podcasts, playlists and guides are made
up too. It measures them playing, stopped and scrolling, then with Trill in the
background and with the screen off (`--states` picks some of these). It counts
wakeups, page timers, messages between the page and the app, and requests as
well. Each view is compared with an empty page, and `over` names what's high.
The whole sweep takes about an hour, so give two runs different `--states` and
`--port`, or name the views:

```bash
android/scripts/profile-ui.mjs --views albums,settings --states stopped --port 5584
```

It says so when the page has a route that isn't in the list in
`android/scripts/profile-views.mjs`.

Compare versions with each other. The figures aren't a phone's: the computer is
faster and draws differently, and the player on the phone itself isn't
measured. After fixing something, check that `biggest restyle` stays small on
the album list.

## The demo

**Try the demo**, on the connect screen, shows Trill without a server. It
fetches one file of free music and audiobooks (about 9 MB) from
trillplayer.com, then works offline. App reviewers use it, and so can anyone
wondering whether to set up a server. Browsing, search, playback, favourites
and downloads work. Radio, settings and anything with other players say they
need a server. **Leave the demo**, in the player menu, deletes it.

The app signs in to an address that isn't on any network, and `Demo.kt` hands
its requests to `DemoServer.kt` on the phone. The file holds the recordings and
a real server's answers about them. `DemoServer.kt` works out only what changes
with use, such as the queue and places in books. The Android TV app doesn't
have the demo.

[demo/catalogue.json](demo/catalogue.json) lists the recordings, with their
licences and sources. To make a new file, build the server, unpack the current
file for its recordings, then run:

```bash
android/demo/make-pack.py <recordings folder> ../trill-website/public/demo/1
```

Make a new one when the shared interface starts asking a server for something
the recorded answers lack. Installed apps keep fetching the same address, so a
new file has to work with them. If it can't, raise `FORMAT` in `DemoServer.kt`
and `make-pack.py`, and publish it in a folder with that number.

## Publishing

Pushing a version tag builds and signs both APKs and attaches them to the
[GitHub release](../DEVELOPING.md).

- **F-Droid's main repository** builds `foss` from the tag, using a recipe drafted in
  [packaging/fdroid](../packaging/fdroid/com.trillplayer.android.yml). It
  publishes our signed APK if its own build matches exactly. Release builds
  therefore use the commit's time, a pinned Rust, and no local paths. Tag
  only committed work, and never replace a release's APK.
- **Trill's own F-Droid repository** is `https://trillplayer.com/fdroid/repo`.
  It offers the `foss` APK from the GitHub release. After a release, run
  [`packaging/fdroid/update-repo.sh ../trill-website`](../packaging/fdroid/update-repo.sh)
  from the root of this repository on the machine that holds the repository key, then publish the
  website. The key is `fdroid-repo.p12` in `~/.config/trill-android`, with its
  password beside it. It signs the list of versions, not the app. Keep a
  protected backup: if it's lost, everyone has to add the repository again.
- **Google Play** takes an app bundle. A version tag also builds one and puts it
  on the internal testing track, once [play-setup.sh](../packaging/play-setup.sh)
  has been run and its two values are saved as GitHub repository variables.
  Move a release to other tracks in Play Console. To build one by hand, run
  `./gradlew :app:bundlePlayRelease`, then sign it with `scripts/sign.sh`.
  The bundle also holds R8's mapping file and the native libraries' symbol
  tables, which Play uses to make crash reports readable. The APKs leave them out.
- Release builds are shrunk by R8, and debug builds aren't. If you add a class
  that's only created by name, keep it in [proguard-rules.pro](app/proguard-rules.pro)
  and try a release build.
- The store text is in [fastlane](../fastlane/metadata/android/en-US). For each
  release, add `changelogs/<versionCode>.txt` (500 characters at most). F-Droid and
  Google Play show it as what’s new.
  The screenshots show a demo library: the artists and albums are invented,
  and the covers use CC0 paintings from the Smithsonian American Art Museum.

## Development

`scripts/test-server.py /path/to/trill` tests the server endpoints for
downloads with a temporary audiobook library. Use `./gradlew :app:lintPlayDebug`
for Android lint.

[Trill Server](../README.md) ·
[Trill for Android TV](../android-tv/README.md)
