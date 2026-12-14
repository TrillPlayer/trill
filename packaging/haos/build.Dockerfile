# Build both players on an amd64 builder. Supervisor only needs the runtime.
FROM rust:1.98-slim-trixie@sha256:4cd829461bd5c4d511c32e269da9cb8929223b666519d8004e35fc8d1d771ab7 AS build
RUN dpkg --add-architecture arm64 && apt-get update && \
    apt-get install -y --no-install-recommends gcc-aarch64-linux-gnu libc6-dev-arm64-cross libpulse-dev:amd64 libpulse-dev:arm64
RUN rustup target add aarch64-unknown-linux-gnu
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
ENV CARGO_PROFILE_RELEASE_STRIP=true \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
RUN cargo build --locked --release --no-default-features --features pulse,aac --bin slimproto-player && \
    cargo build --locked --release --no-default-features --features pulse,aac --bin slimproto-player --target aarch64-unknown-linux-gnu

# Collect only the crates used by this build. Keep their original source notices.
RUN mkdir -p /licenses/source /licenses/encoding_rs && \
    cargo tree --offline --locked --no-default-features --features pulse,aac --prefix none --format "{p}" | \
      sed -E 's/ \(.*//; /^trill-slimproto-player /d' | sort -u > /licenses/dependencies.txt && \
    test -s /licenses/dependencies.txt && \
    while read -r name version; do \
      case "$name" in symphonia*) cp "$CARGO_HOME"/registry/cache/*/"$name-${version#v}.crate" /licenses/source/ || exit 1;; esac; \
    done < /licenses/dependencies.txt && \
    cp "$CARGO_HOME"/registry/src/*/encoding_rs-*/COPYRIGHT "$CARGO_HOME"/registry/src/*/encoding_rs-*/LICENSE-WHATWG /licenses/encoding_rs/ && \
    cp /usr/share/common-licenses/MPL-2.0 /licenses/ && \
    test -f /licenses/source/symphonia-0.5.5.crate && test -f /licenses/source/symphonia-codec-aac-0.5.5.crate

FROM scratch
COPY --from=build /licenses /licenses
COPY --from=build /src/target/release/slimproto-player /amd64/trill-player
COPY --from=build /src/target/aarch64-unknown-linux-gnu/release/slimproto-player /arm64/trill-player
