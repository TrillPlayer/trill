# Distribution review · 12 December 2026

This is an engineering review for the Home Assistant releases. It records
declared licences, packaging choices and remaining decisions. It does not
establish copyright ownership, clear patents or give legal advice.

## Recommendation

Use [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0) for the new HA
packaging, integration and original card code if the rights holders agree.
Keep the Trill server decision separate. No locked crate examined imposes
a blanket GPL requirement on these HA projects. The integration talks to
Trill over HTTP and does not bundle server or firmware code. The player
build consumes its own Cargo project. Neither HA repository includes the
server, authentication material, music or a collection of lyrics.

The [status notes](../STATUS.md) call the original choices provisional.
Publishing a licence grants real rights to recipients. Confirm authority
over the code and assets before distribution. Preserve any existing grants.

| Component | Evidence | Decision or work |
| --- | --- | --- |
| Trill server | GPL-3.0-or-later, confirmed on 21 December 2026. See [LICENSING.md](../../LICENSING.md) | If distributing under the [GPL](https://www.gnu.org/licenses/gpl-3.0.html), include the text, notices, corresponding source and build/install materials as applicable. Review contributor grants before any change. |
| Player | LGPL-2.1-only engine and Apache-2.0 Linux frontend in the player submodule | Include both licences and corresponding source for relinking. Desktop, Android and HAOS (since 0.1.5) decode AAC-LC locally with Symphonia. |
| Relay and Android Rust wrapper | Apache-2.0 in their manifests | Include notices and text in their own releases. The Android app as a whole is GPL-3.0-or-later with a Google Cast exception. |
| HAOS packaging | New launcher, metadata and recipes | Apache-2.0. Publish only the app files and binaries with notices. System packages are installed by the user's local Docker build. |
| HA Songboard | New Python and browser code. No firmware, font file, Python wheels or JavaScript libraries vendored | Apache-2.0. The card uses an original pixel alphabet. Home Assistant Core 2026.12.2 and yarl declare Apache-2.0. aiohttp declares Apache-2.0 AND MIT. They are supplied by HA. |
| Hardware Songboard | New MicroPython code and tools, Apache-2.0 since v0.1.0 (TrillPlayer/songboard) | Releases publish only `songboard-fs.uf2`, Songboard's own files. Trill downloads Pimoroni's MicroPython (MIT and BSD components, and BTstack under Raspberry Pi's Pico W licence) from Pimoroni's release when an admin installs a board, and never redistributes it. |
| Plugins, website and mobile applications | Separate manifests, bundled WASM, Gradle, font and web assets | Separate release reviews needed. Confirm plugin and artwork provenance, service and content rights, and transitive Android and web distribution notices. |

## Dependency evidence

[Inventory](rust-dependencies.tsv) covers 338 distinct external Rust crate
versions across all 12 tracked Cargo lockfiles, including target-specific,
build-only and optional dependencies. Each local crate archive was checked
against the lockfile SHA-256 before reading its packaged Cargo metadata.
Run `python3 docs/licensing/inventory.py` after fetching all locked crates.
This is a manifest inventory, not an audit of every embedded C file or data
table. The server's lockfile contains 17 MPL-2.0 crates, including Symphonia
and CSS parsing components. The only LGPL alternative identified in those
metadata is r-efi, which also offers MIT or Apache-2.0. The server inventory
also includes Unicode data and CDLA-Permissive-2.0 certificate data.

The server no longer runs FFmpeg (December 2026). Its audio worker adds
wavicle (WavPack decoding, MPL-2.0, so its source goes with the MPL crates),
rusty_aac (AAC and HE-AAC decoding and AAC encoding, Apache-2.0), flacenc
(FLAC encoding, Apache-2.0) and ape-decoder (Monkey's Audio, MIT OR
Apache-2.0). The AAC patent note below applies to rusty_aac in server builds
too. Re-run the inventory to refresh the counts above. MP3 encoding uses the
separately installed Debian `lame` package.

### HAOS player 0.1.1 (AAC updated for 0.1.5)

- The selected dependency tree has 21 external Rust crates (20 before 0.1.5 added AAC). Nine are
  unmodified Symphonia 0.5.5 crates. [MPL 2.0 sections 3.1–3.4](https://www.mozilla.org/en-US/MPL/2.0/)
  permit separately licensed code in a larger work while requiring source
  availability and notices for covered files. The app includes the exact
  nine .crate source archives, MPL text and directions in THIRD-PARTY.md.
  If patching them, include the actual modified source. See the
  [Mozilla distribution guidance](https://www.mozilla.org/en-US/MPL/2.0/FAQ/).
- The other 12 offer an Apache option. encoding_rs also carries BSD-3-Clause
  WHATWG data. The app includes that copyright and licence. Preserve the
  [Rust project notices](https://rust-lang.org/policies/licenses/). Review
  updates to the lockfile, compiler and packaging before a new release.
- 0.1.10 adds five crates, for playing a host's own ALAC, WAV and AIFF
  files. Four are unmodified Symphonia 0.5.5 crates (codec-alac, codec-pcm,
  format-isomp4, format-riff) under MPL-2.0, shipped with their source like
  the others. The fifth, extended, is MIT only, so its notice is in
  THIRD-PARTY.md.
- The runtime uses Debian's dynamically linked [PulseAudio](https://www.freedesktop.org/projects/pulseaudio/About/)
  client. It remains replaceable. Keep Debian package notices. Publishing a
  complete prebuilt OCI image would add distribution obligations for the
  bundled packages. Review those packages and corresponding source before
  publishing an image. The HAOS repository distributes the Docker recipe.
- The [AAC patent licensing programme](https://www.via-la.com/licensing-programs/aac/)
  covers decoder products. Patent applicability depends on implementation,
  territory, distribution and existing rights. Get specialist advice before
  distributing an AAC-enabled product commercially. HAOS 0.1.1–0.1.4 omitted
  the decoder. From 0.1.5 (14 December 2026) it includes Symphonia's AAC-LC
  decoder, as the desktop and Android players do. The owner accepted the risk
  for a free, self-hosted player: AAC-LC's core patents date from the late
  1990s and the pool's enforcement targets shipped products. This is not
  patent clearance. Revisit it before selling Trill or bundling it on
  hardware. The player does not decode HE-AAC; Trill converts that.
- HAOS ships no FFmpeg binary. Review [FFmpeg's distribution checklist](https://ffmpeg.org/legal.html)
  against the precise build and configure flags for other releases that bundle it.

## Content and brand

Keep branding and trademark policy separate from software. The Squeezebox
display letters and the Trill Display fonts are drawn from Barlow. Retain
[the OFL](../../branding/fonts/OFL.txt) where any of them is distributed. Do
not bundle third-party album art or lyrics in screenshots or demo fixtures
without permission. The integration relays a household's own Trill output to
authorised HA viewers. Review the terms of every upstream lyrics, artwork,
radio and metadata service separately before enabling public hosting, shared
caches, commercial use or redistribution.

## Private tagged builds

The release workflow packages two Android APKs and native Linux downloads.
The listening guide is built separately from source. Keep the following checks alongside the HAOS review.

| Download | Evidence included | Check before wider distribution |
| --- | --- | --- |
| Android phone and TV | [Native notices and replacement instructions](../../android/NOTICES.md), patched projectM source, shared player source, wrappers, Rust notices, Android runtime coordinates and original presets | Review the resolved AAR/JAR notices, projectM vendored code, codec rights and a complete replacement build on a device. Keep external preset collections out of releases. |
| Linux | Per-package licence files, dependency inventory with locked checksums, MPL crate sources, player source, GitHub source archives and the pinned player source link | Verify both archives remain accessible to recipients. Review embedded data, compiler runtime notices, optional codecs and any local changes. |
| Docker | The same executables and documentation plus Debian packages | Record exact Debian source package versions and obtain corresponding source for redistribution. Review the LAME package and its notices before offering images publicly. |
| Guide | Barlow and its OFL text, branded artwork and screenshots | Clear screenshot content including covers and lyrics, check branding rights and retain notices for browser scripts. |

The Rust inventory uses Cargo metadata. Some dual-licensed crates omit
standalone licence files from their published archives. For those offering
Apache-2.0 we include the common Apache text. Review upstream notices on
updates. The inventory can include build dependencies, and does not cover
system packages or prove rights to artwork.
