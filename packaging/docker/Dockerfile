# Native CI builds the executable once for all three distribution formats.
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS base
LABEL org.opencontainers.image.source="https://github.com/TrillPlayer/trill"
ENV HOME=/tmp
COPY usr/bin/ /usr/bin/
COPY usr/share/doc/ /usr/share/doc/

FROM base AS trill-relay
USER 65531:65531
EXPOSE 7443
ENTRYPOINT ["/usr/bin/trill-relay"]

FROM base AS trill-player
RUN apt-get update && apt-get install -y --no-install-recommends libpulse0 libasound2t64 && rm -rf /var/lib/apt/lists/*
USER 65530:65530
ENTRYPOINT ["/usr/bin/trill-player"]

FROM base AS server-base
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates tzdata bubblewrap util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 65532 -g 65532 /var/lib/trill
ENV HOME=/var/lib/trill
USER 65532:65532
EXPOSE 9000 3483 3483/udp
ENTRYPOINT ["/usr/bin/trill"]
CMD ["--config","/etc/trill/trill.toml","--data-dir","/var/lib/trill","--music","/data/music"]

# Optional experiment. Keep the full server as the default and release target.
FROM server-base AS trill-native
USER 0
RUN apt-get update && apt-get install -y --no-install-recommends lame \
    && lame --version && rm -rf /var/lib/apt/lists/*
USER 65532:65532

FROM server-base AS trill
USER 0
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg \
    && ffmpeg -version && rm -rf /var/lib/apt/lists/*
USER 65532:65532
