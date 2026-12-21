"""Report playing tracks and optionally wait for bedtime playback to finish."""

import json
import os
import sys
import time
import urllib.request


def rpc(url, player, command):
    body = {"id": 1, "method": "slim.request", "params": [player, command]}
    with urllib.request.urlopen(url, json.dumps(body).encode(), timeout=10) as response:
        return json.load(response)["result"]


# Players named in TRILL_BEDTIME_PLAYERS (comma separated, from .env.deploy)
# count as bedtime whenever they play, such as a grown-up's bedroom.
NAMED = {n.strip().casefold() for n in os.environ.get("TRILL_BEDTIME_PLAYERS", "").split(",") if n.strip()}


def bedtime(player, state):
    """A story or bedtime listening: a bedtime or sleep timer running, a
    player under a profile (the children's), or one named as a bedtime player."""
    return (state.get("bedtime_in") is not None or state.get("sleep_in") is not None
            or state.get("profile") is not None or player["name"].casefold() in NAMED)


def playing(url, wait_idle):
    while True:
        # One snapshot includes the timer for each player and its group's mode.
        snapshot = rpc(url, "", ["serverstatus", 0, 2**31 - 1, "picker:1"])
        states = snapshot["picker_states"]
        active = [p for p in snapshot["players_loop"] if states[p["playerid"]]["mode"] == "play"]
        busy = [p["name"] for p in active if bedtime(p, states[p["playerid"]])]
        if not wait_idle or not busy:
            return active
        print(time.strftime("%H:%M"), "waiting for bedtime playback:", ", ".join(busy),
              file=sys.stderr, flush=True)
        time.sleep(30)


if __name__ == "__main__":
    url, wait = sys.argv[1:3]
    try:
        players = playing(url, wait == "1")
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Cannot check Trill playback: {error}", file=sys.stderr)
        sys.exit(1 if wait == "1" else 0)
    if "--check-only" in sys.argv[3:]:
        sys.exit(0)
    for player in players:
        try:
            status = rpc(url, player["playerid"], ["status", "-", "1"])
            title = (status.get("playlist_loop") or [{}])[0].get("title", "")
        except (OSError, ValueError, KeyError, TypeError):
            title = ""
        print(f"{player['name']}\t{title}")
