FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS select
COPY bin /players
RUN cp "/players/$(dpkg --print-architecture)/trill-player" /trill-player && chmod 755 /trill-player

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update && apt-get install -y --no-install-recommends \
        libpulse0 pulseaudio-utils jq util-linux \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 65530 --user-group --home-dir /data/players --no-create-home --shell /usr/sbin/nologin trill
COPY --from=select /trill-player /usr/local/bin/trill-player
COPY LICENSE LICENSE-APACHE THIRD-PARTY.md /usr/share/doc/trill-player/
COPY licenses/ /usr/share/doc/trill-player/licenses/
COPY start.sh players.sh players.jq /opt/trill/
RUN trill-player --help >/dev/null && command -v setpriv
ENTRYPOINT ["/bin/sh", "/opt/trill/start.sh"]
