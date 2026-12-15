#!/bin/bash
set -euo pipefail
players=$(jq -ce -f /opt/trill/players.jq)
# Use Supervisor's /etc/pulse/client.conf for both the socket and default sink.
if outputs=$(timeout 4 pactl list short sinks); then
    printf 'Available audio outputs:\n'
    cut -f2 <<< "$outputs"
else
    echo "Audio service unavailable. Players will retry." >&2
fi

# Keep other rooms playing if one audio device is unplugged.
run_player() {
    local key=$1 name=$2 server=$3 sink=$4 power=$5 child="" rc
    local args=(--id-file "./$key.id" --name "$name")
    [[ -z $server ]] || args+=(--server "$server")
    [[ -z $power ]] || args+=(--power-command /opt/trill/power.sh)
    args+=(--pulse)
    [[ -z $sink ]] || args+=("$sink")
    trap 'if [[ -n $child ]] && kill "$child" 2>/dev/null; then wait "$child" || true; fi; exit 0' TERM INT
    while true; do
        printf '[%s] %s on %s via %s\n' "$key" "$name" "${sink:-HA audio output}" "${server:-LAN discovery}"
        TRILL_POWER_ENTITY=$power trill-player "${args[@]}" &
        child=$!
        rc=0
        wait "$child" || rc=$?
        printf '[%s] Player exited (%s), retrying in five seconds\n' "$key" "$rc" >&2
        sleep 5 &
        child=$!
        wait "$child"
    done
}

workers=()
stop_players() {
    trap - TERM INT
    local pid stopping=()
    for pid in "${workers[@]}"; do
        if kill "$pid" 2>/dev/null; then stopping+=("$pid"); fi
    done
    for pid in "${stopping[@]}"; do wait "$pid" || true; done
}
trap 'exit 0' TERM INT
trap stop_players EXIT
while IFS= read -r player; do
    mapfile -t args < <(jq -r '.id, .name, .server, .sink, .power_entity' <<< "$player")
    run_player "${args[@]}" &
    workers+=("$!")
done <<< "$players"
wait -n
exit 1
