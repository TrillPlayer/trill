# Trill

## Product name

The server is **Trill**. Use this name in the web UI, player discovery, product documentation, and user-facing messages. The household instance advertises itself as `Trill`.

Use [branding/README.md](branding/README.md) for UI colours, typography, and light and dark artwork.

The Rust package and executable are named `trill`, and the systemd unit is `trill.service`. The configuration is `~/.config/trill/trill.toml` and the data lives in `~/.local/share/trill`. Preserve configured server UUIDs so hardware and control apps keep their existing server identity.

## Local deployment

See [DEPLOYMENT.local.md](DEPLOYMENT.local.md) for this household's setup. Build with `cargo build --release --locked --offline -j 8`, restart `trill.service` with `systemctl --user restart trill.service`, and verify the live server after deploying changes.

## Admin API access for agents

Admin-only API calls work from this machine with a token from `~/.config/trill/agent-tokens` (one `name token` per line, mode 600), sent as `Authorization: Bearer <token>` to `http://127.0.0.1:9000`. Add your own line if there isn't one for you. See [docs/agent-access.md](docs/agent-access.md).
