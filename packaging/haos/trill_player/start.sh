#!/bin/sh
set -eu
# Supervisor owns /data and its options file. Only the player IDs need writes.
umask 077
test ! -L /data/players
install -d -m 700 -o trill -g trill /data/players /tmp/trill
# /data itself can be private to root. Retain access only to the ID directory.
cd /data/players
# The settings page (Home Assistant's "Open web UI"), as its own user. Only
# the ingress proxy may reach it (httpd.conf).
install -d -m 700 -o trillweb -g trillweb /tmp/trillweb
env -i PATH=/usr/local/bin:/usr/bin:/bin HOME=/tmp/trillweb XDG_RUNTIME_DIR=/tmp/trillweb LANG=C.UTF-8 \
    SUPERVISOR_TOKEN="${SUPERVISOR_TOKEN:-}" \
    busybox httpd -p 18436 -h /opt/trill/www -c /opt/trill/httpd.conf -u trillweb:trillweb
# Supervisor's API token reaches the players only to switch the power
# entities chosen in the options.
token=
if jq -e '[.power_entity, (.extra_players // [])[].power_entity] | any(. != null and . != "")' /data/options.json >/dev/null; then
    token=${SUPERVISOR_TOKEN:-}
fi
exec setpriv --reuid=trill --regid=trill --clear-groups --no-new-privs \
    --bounding-set=-all env -i PATH=/usr/local/bin:/usr/bin:/bin \
    HOME=/tmp/trill XDG_RUNTIME_DIR=/tmp/trill LANG=C.UTF-8 SUPERVISOR_TOKEN="$token" /bin/bash /opt/trill/players.sh < /data/options.json
