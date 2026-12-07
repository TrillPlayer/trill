#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$0")"
cargo build --locked --release --target wasm32-unknown-unknown
install -m 0644 target/wasm32-unknown-unknown/release/trill_plugin_apple_catalogue.wasm apple-catalogue.wasm
