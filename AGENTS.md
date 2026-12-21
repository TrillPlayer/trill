# Trill

## Product name

The server is **Trill**. Use this name in the web UI, player discovery, product documentation, and user-facing messages.

Use [branding/README.md](branding/README.md) for UI colours, typography, and light and dark artwork.

The Rust package and executable are named `trill`, and the systemd unit is `trill.service`. The configuration is `~/.config/trill/trill.toml` and the data lives in `~/.local/share/trill`. Preserve configured server UUIDs so hardware and control apps keep their existing server identity.

## Focused work and testing

Read the relevant code and local guidance first. Research only unresolved questions. Filter logs and diffs to the relevant lines, keep updates brief and avoid repeating checks unless something changed or the result was inconclusive.

Start with the smallest check that verifies the changed behaviour. Expand coverage if a failure, shared dependency or the user's request warrants it.

- **Prose and agent instructions** — review the diff and run `git diff --check` on the edited files. Skip builds and tests for wording-only changes.
- **UI** — The user tests the interface. Do not take screenshots or run interactive UI checks unless the user explicitly asks. Keep relevant syntax and build checks. Skip unrelated builds and OpenSubsonic tests.
- **Server** — use `cargo test --locked --offline <filter>` for affected modules and integrations. Run the full suite for project-wide risk or when requested.

## Android phone and TV updates

**Never install Gradle’s raw APK on the user’s devices.** The phone and TV use the same Trill test signing key. Follow [the signed update procedure](android/AGENTS.md#updating-the-users-phone-or-tv) before any install, including shared web changes. Verify the installed certificate first. Never uninstall or clear data to fix a mismatch.

## Shared checkout and deployment

The primary checkout is shared by several agents. Never stash, reset, check out over or otherwise overwrite others' changes. Save a backup patch with `git diff HEAD` before merging work from elsewhere. Land that work here before deploying.

Deploy completed server and embedded web changes. Skip server deployment for documentation, agent instructions and Android-only changes.

1. If `scripts/deploy.sh` is waiting or running in this checkout, let it finish. Check the recorded source under `~/.local/share/trill/deploys/last/` before deciding whether another deploy is needed.
2. Follow `DEPLOYMENT.local.md` when present. Deploy straight away, for a requested deployment or after code changes alike: don't check the time or wait for bedtime playback, and don't pass `--wait-idle` (it remains for manual use). The streamer carries hardware players playing library files and audiobooks through the restart. The user accepts that the web player, Cast, AirPlay, relay players, live radio and internet passthrough drop.
3. Deploy only with `scripts/deploy.sh` from the primary checkout. The ignored `.env.deploy` can pin its path with `TRILL_DEPLOY_ROOT` and set an optional `TRILL_BUILD_CACHE`. The script backs up the source, builds, restarts `trill.service` and records the deploy. Never copy a binary into place.
4. Verify the live server and the changed behaviour. Report a waiting deployment as pending.

Players connect through `trill-streamer.service` (see DEVELOPING.md, "The streamer"), so restarting `trill.service` doesn't interrupt playback. `deploy.sh` restarts the streamer only when `trill --streamer-protocol` changes and nothing is playing; never restart it by hand while anyone is listening. Its log is `streamer.log` in the data directory.

## Admin API access for agents

Admin-only API calls work over loopback with a token from `~/.config/trill/agent-tokens` (one `name token` per line, mode 600), sent as `Authorization: Bearer <token>` to `http://127.0.0.1:9000`. Add your own line if there isn't one for you. See [docs/agent-access.md](docs/agent-access.md).
