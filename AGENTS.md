# Trill

## Product name

The server is **Trill**. Use this name in the web UI, player discovery, product documentation, and user-facing messages. The household instance advertises itself as `Trill`.

Use [branding/README.md](branding/README.md) for UI colours, typography, and light and dark artwork.

The Rust package and executable are named `trill`, and the systemd unit is `trill.service`. The configuration is `~/.config/trill/trill.toml` and the data lives in `~/.local/share/trill`. Preserve configured server UUIDs so hardware and control apps keep their existing server identity.

## Android phone and TV updates

**Never install Gradle’s raw APK on Oli’s devices.** Both use the same Trill test signing key. Follow [the signed update procedure](android/AGENTS.md#updating-olis-phone-or-tv) before any install, including shared web changes. Verify the installed certificate first. Never uninstall or clear data to fix a mismatch.

## Local deployment

See [DEPLOYMENT.local.md](DEPLOYMENT.local.md) for this household's setup. Deploy with `scripts/deploy.sh` from `/ned/projects/trill`: it backs up the source state, builds with `cargo build --release --locked --offline -j 8`, restarts `trill.service`, and records the deploy. Verify the live server afterwards.

## Shared working copy and deploys

The working copy in `/ned/projects/trill` is the source of truth, and several agents work in it at once. Never stash, reset, check out over or otherwise overwrite other agents' uncommitted changes.

When you work somewhere else (a temp folder, a worktree or a branch), land the work in `/ned/projects/trill` before deploying. Never copy a binary into place.

Deploy only with `scripts/deploy.sh`. It records the source of every deploy under `~/.local/share/trill/deploys/` and refuses to deploy if the live server was last deployed from anywhere else. Take a backup patch (`git diff HEAD`) before merging anything into the working copy.

Avoid restarting while a bedtime player is playing unless Oli says so. `scripts/deploy.sh --wait-idle` waits for them.

## Admin API access for agents

Admin-only API calls work from this machine with a token from `~/.config/trill/agent-tokens` (one `name token` per line, mode 600), sent as `Authorization: Bearer <token>` to `http://127.0.0.1:9000`. Add your own line if there isn't one for you. See [docs/agent-access.md](docs/agent-access.md).
