#!/usr/bin/env bash
# Build and deploy the live Trill server from the shared working copy.
#
#   scripts/deploy.sh                      build, back up the source state, restart
#   scripts/deploy.sh --wait-idle          wait while bedtime players play (a bedtime or sleep
#                                          timer, a profile such as Kids, or TRILL_BEDTIME_PLAYERS)
#   scripts/deploy.sh --skip-playback-check  deploy without querying players
#   scripts/deploy.sh --force "reason"     deploy even though the last deploy came from elsewhere
#
# With trill-streamer.service installed, players keep playing through the
# restart; the streamer itself restarts only for a new streamer protocol.
#
# Every deploy records the exact source it was built from under
# ~/.local/share/trill/deploys/<timestamp>/, so a later deploy can never
# silently drop work that was live before.
set -euo pipefail

root=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
# Optional, ignored host settings. The previous deployment also pins the checkout.
if [[ -f "$root/.env.deploy" ]]; then source "$root/.env.deploy"; fi
export TRILL_BEDTIME_PLAYERS=${TRILL_BEDTIME_PLAYERS:-}
REPO=${TRILL_DEPLOY_ROOT:-$root}
DEPLOYS="$HOME/.local/share/trill/deploys"
RPC=http://127.0.0.1:9000/jsonrpc.js

force_reason=""
wait_idle=0
skip_playback_check=0
while [ $# -gt 0 ]; do
  case "$1" in
    --force) force_reason="${2:-}"; [ -n "$force_reason" ] || { echo "--force needs a reason" >&2; exit 2; }; shift 2 ;;
    --wait-idle) wait_idle=1; shift ;;
    --skip-playback-check) skip_playback_check=1; shift ;;
    -h|--help) sed -n '2,11p' "$0"; exit 0 ;;
    *) echo "Unknown option: $1" >&2; exit 2 ;;
  esac
done
if ((wait_idle && skip_playback_check)); then
  echo "Choose either --wait-idle or --skip-playback-check." >&2
  exit 2
fi

top=$(git rev-parse --show-toplevel 2>/dev/null || true)
if [[ "$root" != "$REPO" || "$top" != "$REPO" ]]; then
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

now_playing=""
if (( ! skip_playback_check )); then
  now_playing=$(python3 scripts/deploy_playback.py "$RPC" "$wait_idle")
fi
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

# Optionally relocate intermediate files without moving target/release/trill.
(
  cache=${TRILL_BUILD_CACHE:-}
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

# A story may have started during the build.
if [[ "$wait_idle" == 1 ]]; then
  python3 scripts/deploy_playback.py "$RPC" "$wait_idle" --check-only
fi
# The streamer (trill-streamer.service) keeps players playing through the
# restart below. It runs on and is restarted only when the new build speaks
# another streamer protocol, and only while nothing is playing.
if systemctl --user cat trill-streamer.service >/dev/null 2>&1; then
  new_protocol=$(target/release/trill --streamer-protocol)
  if ! systemctl --user is-active --quiet trill-streamer.service; then
    echo "Starting trill-streamer.service"
    systemctl --user start trill-streamer.service
  else
    pid=$(systemctl --user show -p MainPID --value trill-streamer.service)
    old_protocol=$("/proc/$pid/exe" --streamer-protocol 2>/dev/null || echo unknown)
    if [[ "$old_protocol" == "$new_protocol" ]]; then
      echo "Streamer (pid $pid) speaks protocol $old_protocol: leaving it running"
    else
      busy=$(python3 scripts/deploy_playback.py "$RPC" 0 2>/dev/null || true)
      if [[ -n "$busy" ]]; then
        echo "WARNING: the streamer speaks protocol $old_protocol, this build $new_protocol, but these players are playing:" >&2
        echo "$busy" | sed 's/^/  /' >&2
        echo "Leaving the streamer running; players can't reach the new server until 'systemctl --user restart trill-streamer.service'." >&2
      else
        echo "Restarting the streamer: protocol $old_protocol -> $new_protocol"
        systemctl --user restart trill-streamer.service
      fi
    fi
  fi
fi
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
