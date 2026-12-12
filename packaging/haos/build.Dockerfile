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
RUN cargo build --locked --release --bin slimproto-player && \
    cargo build --locked --release --bin slimproto-player --target aarch64-unknown-linux-gnu

FROM scratch
COPY --from=build /src/target/release/slimproto-player /amd64/trill-player
COPY --from=build /src/target/aarch64-unknown-linux-gnu/release/slimproto-player /arm64/trill-player
