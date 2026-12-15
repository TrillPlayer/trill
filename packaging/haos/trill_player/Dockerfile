FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS select
COPY bin /players
RUN cp "/players/$(dpkg --print-architecture)/trill-player" /trill-player && chmod 755 /trill-player

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0
RUN apt-get update && apt-get install -y --no-install-recommends \
        libpulse0 pulseaudio-utils jq util-linux curl ca-certificates busybox \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 65530 --user-group --home-dir /data/players --no-create-home --shell /usr/sbin/nologin trill \
    && useradd --uid 65531 --user-group --home-dir /tmp/trillweb --no-create-home --shell /usr/sbin/nologin trillweb
COPY --from=select /trill-player /usr/local/bin/trill-player
COPY LICENSE LICENSE-APACHE THIRD-PARTY.md /usr/share/doc/trill-player/
COPY licenses/ /usr/share/doc/trill-player/licenses/
COPY start.sh players.sh players.jq power.sh httpd.conf /opt/trill/
COPY www/ /opt/trill/www/
COPY logo.png /opt/trill/www/logo.png
COPY logo-dark.png /opt/trill/www/logo-dark.png
RUN chmod 755 /opt/trill/power.sh /opt/trill/www/cgi-bin/api && busybox httpd --help 2>&1 | grep -q Usage && trill-player --help >/dev/null && command -v setpriv && command -v curl
ENTRYPOINT ["/bin/sh", "/opt/trill/start.sh"]
