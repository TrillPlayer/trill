#!/bin/bash
# Called by the player with `on` or `off` when it is switched on or off in
# Trill: switch the Home Assistant entity chosen for it to match.
set -euo pipefail
case ${1:-} in on | off) ;; *) echo "power.sh: expected on or off" >&2; exit 2 ;; esac
[[ -n ${TRILL_POWER_ENTITY:-} && -n ${SUPERVISOR_TOKEN:-} ]] || { echo "power.sh: no entity or no Home Assistant access" >&2; exit 2; }
body=$(jq -cn --arg entity "$TRILL_POWER_ENTITY" '{entity_id: $entity}')
for attempt in 1 2 3; do
    if curl -fsS --max-time 10 -o /dev/null -X POST \
        -H "Authorization: Bearer $SUPERVISOR_TOKEN" -H "Content-Type: application/json" \
        -d "$body" "http://supervisor/core/api/services/homeassistant/turn_$1"; then
        exit 0
    fi
    sleep $((attempt * 2))
done
exit 1
