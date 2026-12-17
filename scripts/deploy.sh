#!/usr/bin/env bash
# Build and deploy the live Trill server from the shared working copy.
#
#   scripts/deploy.sh                      build, back up the source state, restart
#   scripts/deploy.sh --wait-idle          first wait until no bedtime player is playing
#   scripts/deploy.sh --force "reason"     deploy even though the last deploy came from elsewhere
#
# Every deploy records the exact source it was built from under
# ~/.local/share/trill/deploys/<timestamp>/, so a later deploy can never
# silently drop work that was live before.
set -euo pipefail

REPO=/ned/projects/trill
DEPLOYS="$HOME/.local/share/trill/deploys"
RPC=http://127.0.0.1:9000/jsonrpc.js
BEDTIME_PLAYERS="Willow Katie Bedroom"

force_reason=""
wait_idle=0
while [ $# -gt 0 ]; do
  case "$1" in
    --force) force_reason="${2:-}"; [ -n "$force_reason" ] || { echo "--force needs a reason" >&2; exit 2; }; shift 2 ;;
    --wait-idle) wait_idle=1; shift ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done

top=$(git rev-parse --show-toplevel 2>/dev/null || true)
if [ "$top" != "$REPO" ]; then
  echo "Refusing to deploy: this checkout is '${top:-not a git repository}', not $REPO." >&2
  echo "Land your changes in $REPO first, then deploy from there." >&2
  exit 1
fi
cd "$REPO"

# The previous deploy must have come from the same working copy.
if [ -e "$DEPLOYS/last" ]; then
  last_path=$(sed -n 's/^path=//p' "$DEPLOYS/last/record" 2>/dev/null || sed -n 's/^path=//p' "$DEPLOYS/last" 2>/dev/null || true)
  if [ -n "$last_path" ] && [ "$last_path" != "$REPO" ]; then
    if [ -z "$force_reason" ]; then
      echo "Refusing to deploy: the live server was last deployed from $last_path, not $REPO." >&2
      echo "Its source is recorded in $(readlink -f "$DEPLOYS/last"). Merge that work here first," >&2
      echo "or run with --force \"reason\" if you are sure nothing will be lost." >&2
      exit 1
    fi
    echo "WARNING: last deploy came from $last_path; forcing: $force_reason" >&2
  fi
fi

playing() {
  python3 - "$RPC" <<'PY' 2>/dev/null || true
import json, sys, urllib.request
url = sys.argv[1]
def rpc(p, c):
    req = urllib.request.Request(url, json.dumps({"id": 1, "method": "slim.request", "params": [p, c]}).encode())
    return json.loads(urllib.request.urlopen(req, timeout=10).read())["result"]
for pl in rpc("", ["players", "0", "100"]).get("players_loop", []):
    s = rpc(pl["playerid"], ["status", "-", "1"])
    if s.get("mode") == "play":
        title = (s.get("playlist_loop") or [{}])[0].get("title", "")
        print(f"{pl['name']}\t{title}")
PY
}

if [ "$wait_idle" = 1 ]; then
  while :; do
    busy=$(playing | awk -F'\t' -v names="$BEDTIME_PLAYERS" 'BEGIN{split(names,n," "); for(i in n) b[n[i]]=1} b[$1]{print $1}')
    [ -z "$busy" ] && break
    echo "$(date +%H:%M) waiting for bedtime players: $(echo $busy)"
    sleep 300
  done
fi

now_playing=$(playing)
if [ -n "$now_playing" ]; then
  echo "WARNING: these players are playing and will be interrupted by the restart:" >&2
  echo "$now_playing" | sed 's/^/  /' >&2
fi

stamp=$(date +%Y%m%d-%H%M%S)
dir="$DEPLOYS/$stamp"
mkdir -p "$dir"
git diff --binary HEAD > "$dir/source.patch"
git ls-files -o --exclude-standard -z | tar --null -czf "$dir/untracked.tar.gz" -T -
git rev-parse HEAD > "$dir/head"
git status --short > "$dir/status"
if [ -n "$now_playing" ]; then echo "$now_playing" > "$dir/playing"; fi
if [ -n "$force_reason" ]; then echo "$force_reason" > "$dir/force-reason"; fi
echo "Source state backed up to $dir"

# Keep Cargo's intermediates and compiler scratch files on the household
# SSD when available. Cargo still writes the executable to target/release.
(
  cache=/steam/trill-caches
  if [[ -d "$cache" && -w "$cache" ]]; then
    if [[ -z "${CARGO_BUILD_BUILD_DIR:-}" ]]; then
      export CARGO_BUILD_BUILD_DIR="$cache/cargo/{workspace-path-hash}"
    fi
    mkdir -p "$cache/tmp"
    export TMPDIR="$cache/tmp"
    echo "Building with cache $CARGO_BUILD_BUILD_DIR"
  fi
  cargo build --release --locked --offline -j 8
)

systemctl --user restart trill.service
for _ in $(seq 1 30); do
  systemctl --user is-active --quiet trill.service && break
  sleep 1
done
systemctl --user is-active --quiet trill.service || { echo "trill.service did not become active" >&2; exit 1; }

{
  echo "path=$REPO"
  echo "head=$(cat "$dir/head")"
  echo "diff_sha256=$(sha256sum "$dir/source.patch" | cut -d' ' -f1)"
  echo "untracked_sha256=$(sha256sum "$dir/untracked.tar.gz" | cut -d' ' -f1)"
  echo "time=$(date -Is)"
  echo "binary_sha256=$(sha256sum target/release/trill | cut -d' ' -f1)"
  if [ -n "$force_reason" ]; then echo "force_reason=$force_reason"; fi
} > "$dir/record"
ln -sfn "$stamp" "$DEPLOYS/last"
echo "Deployed. Record: $dir/record"
