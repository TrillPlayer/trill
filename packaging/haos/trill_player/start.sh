#!/bin/sh
set -eu
# Supervisor owns /data and its options file. Only the player IDs need writes.
umask 077
test ! -L /data/players
install -d -m 700 -o trill -g trill /data/players /tmp/trill
# /data itself can be private to root. Retain access only to the ID directory.
cd /data/players
exec setpriv --reuid=trill --regid=trill --clear-groups --no-new-privs \
    --bounding-set=-all env -i PATH=/usr/local/bin:/usr/bin:/bin \
    HOME=/tmp/trill XDG_RUNTIME_DIR=/tmp/trill LANG=C.UTF-8 /bin/bash /opt/trill/players.sh < /data/options.json
