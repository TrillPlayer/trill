# Trill Player dependency notices

The Trill Player executable is provided under the Apache License 2.0
(see LICENSE). The program includes third-party components with their own
terms. See `licenses/dependencies.txt` for the compiled Rust dependency list.

## Symphonia

Copyright The Project Symphonia Developers. The unmodified Symphonia crates
are covered by the Mozilla Public License 2.0. The exact corresponding
source archives are included in `licenses/source/` beside the player.
Each .crate is a gzip-compressed tar archive. See `licenses/MPL-2.0` for
the licence, which continues to apply to those files.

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
