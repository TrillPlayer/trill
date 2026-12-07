# Agent access to the admin API

Software agents working on this server can use admin-only parts of the web
API without a person's sign-in. These are agents run by the owner, such as a
coding assistant deploying and checking changes.

## How it works

- **Where tokens live:** `agent-tokens` next to the config file
  (`~/.config/squeeze-rs/agent-tokens` here). Put one token per line as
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

Look for a line with your name in `~/.config/squeeze-rs/agent-tokens`. If
there isn't one, add one with a fresh random token:

```sh
F=~/.config/squeeze-rs/agent-tokens
(umask 077; touch "$F"; printf '%s %s\n' "myname" "$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')" >> "$F")
```

Then call the API:

```sh
T=$(awk '$1=="myname"{print $2}' ~/.config/squeeze-rs/agent-tokens)
curl -s -H "Authorization: Bearer $T" http://127.0.0.1:9000/api/genres/lookup
```

Keep tokens out of logs, commits and anything sent off this machine. The
token covers the web API (`/api/...`). Player control over JSON-RPC
(`/jsonrpc.js`) needs no token.
