# Agent access to the admin API

Software agents working on this server can use admin-only parts of the web
API without a person's sign-in. These are agents run by the owner, such as a
coding assistant deploying and checking changes.

## How it works

- **Where tokens live:** `agent-tokens` next to the config file
  (`~/.config/trill/agent-tokens` here). Put one token per line as
  `name token`. Lines starting with `#` are comments. A token is 32
  characters or more.
- **File permissions:** the file must be readable only by its owner
  (`chmod 600`), or Trill ignores it.
- **Sending a token:** include `Authorization: Bearer <token>` in the
  request.
- **Where requests must come from:** only requests made to the server over
  loopback (`http://127.0.0.1:9000`) are accepted. A request through a
  proxy, or one carrying `X-Forwarded-For` or `Forwarded`, isn't.
- **What the token can do:** it acts as an admin named `<name> (agent)`, and
  the audit log records it under that name.
- **Changes take effect at once:** Trill re-reads the file whenever it
  changes, so there's no restart. To revoke a token, delete its line.

## For an agent

Look for a line with your name in `~/.config/trill/agent-tokens`. If
there isn't one, add one with a fresh random token:

```sh
F=~/.config/trill/agent-tokens
(umask 077; touch "$F"; printf '%s %s\n' "myname" "$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')" >> "$F")
```

Then call the API:

```sh
T=$(awk '$1=="myname"{print $2}' ~/.config/trill/agent-tokens)
curl -s -H "Authorization: Bearer $T" http://127.0.0.1:9000/api/genres/lookup
```

Keep tokens out of logs, commits and anything sent off this machine. The
token covers the web API (`/api/...`). Player control over JSON-RPC
(`/jsonrpc.js`) needs no token.

## Trill as an MCP server

The same token opens Trill's MCP endpoint, `http://127.0.0.1:9000/mcp`
(streamable HTTP). Its tools play and queue music on any player, browse and
search the library, read listening history and discovery data (similar
artists, top tracks), show notes on a player's Now Playing screen, read the
Medic, and call any admin API (tags, genres, covers, Medic fixes, plugin
actions). Changes are written to the audit log.

To give Claude Code these tools (one line, run once):

```sh
claude mcp add --transport http trill http://127.0.0.1:9000/mcp \
  --header "Authorization: Bearer $(awk '$1=="claude"{print $2}' ~/.config/trill/agent-tokens)"
```

A page driven by an agent (for example a headless browser sending the token
in every request, to take screenshots) skips the "Who's listening?" picker.

## The Ask panel

Admins get an **Ask** button in the web app. The conversation runs an agent
on the server with the same tools. Choose it in **Settings → Agent** (saved
into `[assistant]` in the config; an API key pasted there goes into
`anthropic-key` beside it and is never sent back to the browser):

| Backend | Runs | Sign-in | Tools it gets |
| --- | --- | --- | --- |
| `claude` (default) | The Claude Code CLI | Its own (`claude` once, or `ANTHROPIC_API_KEY`) | Trill's MCP tools, web search and fetch |
| `codex` | `codex exec` | Its own (`codex login`, or `CODEX_API_KEY`) | Trill's MCP tools; its shell runs in Codex's read-only sandbox |
| `copilot` | GitHub Copilot CLI in prompt mode | Its own (`copilot` then `/login`, or `COPILOT_GITHUB_TOKEN`) | Trill's MCP tools and web fetch; shell and file writes denied |
| `api` | The Claude API directly | An API key | Trill's tools |

The agent CLIs run with none of your own settings for them (no other MCP
servers, instructions or project files), in `<data_dir>/assistant`, and reach
Trill at `http://127.0.0.1:<http_port>/mcp` with a token Trill makes at each
start. Settings → Agent shows which of them are installed. Codex can't switch
its shell off, only sandbox it read-only, so it can read files Trill's user
can read; choose Claude Code, Copilot or the API if that matters. Other agents
(Gemini CLI, opencode and the like) aren't supported yet: each needs its own
way of being given Trill's tools and nothing else, and its own output parser.

The agent can turn a conversation into a session on a player:

- **DJ:** Trill wakes the agent when the queue is down to two songs or the
  listener skips songs, so it tops the set up and steers away from skips.
- **Tour:** Trill wakes it at every new song, and it introduces the song on
  the Now Playing screen.

Sessions end when stopped in the panel, when the player is switched off, or
after four hours. The agent's runs use a token Trill makes at each start and
keeps only in memory.

## Trill in Docker

The Ask panel works in Docker, but the image has no agent CLIs in it. Out of
the box, use the API backend: mount a key file read-only and point at it.

```toml
[assistant]
backend = "api"
api_key_file = "/run/secrets/anthropic-key"
```

To use an agent CLI instead, build on the image and install it, for example
`FROM ghcr.io/trillplayer/trill:$VERSION`, then as root put the `claude`,
`codex` or `copilot` binary in `/usr/local/bin` and switch back to user
`65532`. Its sign-in lives under Trill's home, `/var/lib/trill` (`.claude`,
`.codex` or `.copilot`), which is the state volume, so sign in once with
`docker exec -it <container> claude` (or `codex login --device-auth`, or
`copilot` then `/login`), or pass the agent's own key in the environment
(`ANTHROPIC_API_KEY`, `CODEX_API_KEY`, `COPILOT_GITHUB_TOKEN`). The agent
reaches Trill's tools inside the container, so nothing else needs opening,
but it needs outbound HTTPS. Codex's sandbox uses Linux namespaces, which
some Docker hosts block, as with Trill's media isolation.
