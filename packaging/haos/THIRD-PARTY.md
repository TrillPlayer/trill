# Trill Player dependency notices

The shared Trill engine uses LGPL-2.1-only (LICENSE). The Linux frontend
uses Apache-2.0 (LICENSE-APACHE). See licenses/dependencies.txt for crates.
You may modify the engine and reverse engineer the program to debug changes.
The corresponding engine and application sources are included as
licenses/player.tar.gz. Extract the archive, edit the engine and rebuild
with Rust 1.98 and libpulse-dev using the following command.

    cargo build --locked --release --no-default-features --features pulse,aac

Replace bin/amd64/trill-player or bin/arm64/trill-player with
target/release/slimproto-player for your architecture and rebuild the local
app. The cross-build recipe is included as licenses/build.Dockerfile.
Source repository at https://github.com/TrillPlayer/trill-slimproto-player

## Symphonia

Copyright The Project Symphonia Developers. The unmodified Symphonia crates
are covered by the Mozilla Public License 2.0. The exact corresponding
source archives are included in `licenses/source/` beside the player.
Each .crate is a gzip-compressed tar archive. See `licenses/MPL-2.0` for
the licence, which continues to apply to those files.

## AAC

AAC, HE-AAC and HE-AAC v2 are decoded by rusty_aac, a pure-Rust decoder
used under Apache-2.0 (see LICENSE-APACHE).

## Other Rust components

For the other crates in the supplied list we use the Apache-2.0 option.
The Rust standard library is included under its applicable terms, including
[the Rust project's third-party notices](https://doc.rust-lang.org/1.98.0/copyright.html).
The encoding_rs library includes WHATWG data under BSD-3-Clause.
See `licenses/encoding_rs/` for the copyright and data terms.

## Runtime

Home Assistant builds the container locally. Debian supplies its system tools
and shared libraries, including dynamically linked libpulse. See the Debian
copyright files in /usr/share/doc inside the resulting container. System
libraries may be replaced with compatible versions. No server, firmware,
music, lyrics or album artwork is distributed in this app.
