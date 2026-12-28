# trusty-console

`trusty-console` is a web console that detects running trusty services and shows them as a home page with one card per service.

Set it up and configure it through the Architect: run the installer, then `tm architect`. The commands below are the manual route, kept for reference.

Web dashboard that detects the trusty services running on your machine and
shows a home page with a card per service.

## Phase 0 (P0) scope

- Service detection: `trusty-search`, `trusty-memory`, `trusty-analyze`
- Three status levels: **Running** (daemon up + health-checked), **Available**
  (binary on PATH, no daemon), **Absent** (binary not installed)
- Embedded Svelte SPA served from the binary
- `GET /api/console/services` JSON API
- Unix socket `{data_dir}/trusty-console.sock` (`0600`, owner uid only):
  JSON-RPC `console.health` and `console.fleet_status` (the same snapshot as
  `GET /api/console/services`). Types: `trusty_common::console_rpc`

## Usage

```bash
# Start the console (default: 127.0.0.1:7788 — localhost only)
trusty-console serve

# Custom port + open browser
trusty-console serve --http 127.0.0.1:9000 --open

# Expose on both localhost AND the machine's Tailscale IPv4 (tailnet + loopback)
trusty-console serve --tailscale
```

Do not bind `0.0.0.0`. A wildcard listener has no tailnet address
of its own, so the peer gate (below) refuses every request on it, local ones
included. Use `--tailscale` for tailnet access.

## Tailscale / tailnet exposure

`--tailscale` is the recommended way to make the console durable across tailnet
sessions without exposing it on the public LAN.

### How it works

When `--tailscale` is passed (or `TRUSTY_CONSOLE_BIND=tailscale` is set), the
console:

1. Runs `tailscale ip -4` to detect the machine's Tailscale IPv4 (e.g.
   `100.x.y.z`).
2. Binds **two** TCP listeners on the configured port:
   - `127.0.0.1:<port>` — loopback, for local tooling.
   - `<ts-ip>:<port>` — Tailscale IP, behind the tailnet peer gate.
3. Serves the same router on both listeners.

### Access model

Loopback listeners are served ungated. Every other listener — the
`--tailscale` address, or any non-loopback `--http` / `TRUSTY_CONSOLE_BIND`
address — goes through the tailnet peer gate, on every route. The gate serves
a request only when the peer node belongs to this machine's own Tailscale login
and is untagged, the `Host` header names that listener exactly, and any
`Origin` is that same address. Anything else, including a peer whose identity
`tailscale whois` cannot determine, gets `403`.

Only the primary (loopback) address is written to the discovery file.

### Owner asks (owner login and owner token)

An assistant ask goes to the ask daemon as the owner's, which lets it propose
and approve owner-only actions such as sending mail, only when all of these
hold:

- the tailnet listener's peer gate admitted the request (not loopback);
- `tailscale whois` reports an untagged node whose login equals the
  configured owner login;
- the request carries one `X-TA-Owner-Token` header equal to the content of
  the owner token file, compared in constant time.

The host's own node is untagged, so any local process that dials the tailnet
address carries the owner's whois identity. The token is what tells the
owner's mobile gateway apart from such a process (#13070).

Both settings live in `~/.trusty-tools/trusty-console/config.yaml`, so
`trusty-console service install` (which rewrites the launchd plist with only
`PATH` and the assistants root in its environment) keeps them:

```yaml
assistants:
  owner_login: <owner-login>
  owner_token_file: "~/Library/Application Support/Trusty Mobile Gateway/owner-token"
```

`TRUSTY_CONSOLE_OWNER_LOGIN` and `TRUSTY_CONSOLE_OWNER_TOKEN_FILE`, when set
and not blank, override the two keys. Both are read once at startup; the
token file is read on each owner ask, so a rotated token needs no restart.

The token file lives in the mobile gateway's state directory, because the
gateway holds it; the console, the gateway and ta-chat run as the same user
and each read it there. Create it once, as that user:

```bash
F="$HOME/Library/Application Support/Trusty Mobile Gateway/owner-token"
(umask 077 && openssl rand -hex 32 > "$F")
chmod 600 "$F"
```

The console never creates or prints it. The mobile gateway adds it as the
header; ta-chat checks it and forwards it only on an owner ask
(`crates/trusty-assistants/prototype/mobile-gateway/README.md`).

Every failure is "not the owner's", and the ask still runs as a non-owner
ask: owner login or token file not configured, a broken `config.yaml`, no
header, a wrong or wrong-length token, a repeated header, a token file that
is missing, not a regular file, shorter than 32 bytes, or carries any group
or other permission bit (use `0600`), a tagged node, another login, or the
loopback listener. A request on the loopback listener is never the owner's,
whatever headers it carries, the token included; `tailscale serve` forwards
to that listener, so serve traffic is never the owner's either. The console
ignores any client-supplied origin and refuses an `origin` field in the ask
body with `400`. The per-ask log line records `owner` and an `owner_token`
fact (`not_checked`, `absent`, `rejected`, `unavailable`, `accepted`); it
never records the token, and the startup line never records the login.

If `tailscale ip -4` fails (Tailscale not installed / not running), a warning
is logged and the server falls back to localhost-only — it does **not** crash.

### Tailnet URL

```
http://100.x.y.z:7788
```

Replace `100.x.y.z` with the machine's Tailscale IP (shown in `tailscale status`
or `tailscale ip -4`).

### Bind precedence (highest to lowest)

| Priority | Mechanism | Example |
|---|---|---|
| 1 | `--http <addr>` (non-default value) | `--http 127.0.0.1:9000` |
| 2 | `TRUSTY_CONSOLE_BIND` env var | `TRUSTY_CONSOLE_BIND=tailscale` |
| 3 | `--tailscale` flag | `trusty-console serve --tailscale` |
| 4 | Default | `127.0.0.1:7788` (local only) |

`TRUSTY_CONSOLE_BIND` accepts:
- `tailscale` — dual-listener mode (loopback + Tailscale IP).
- Any `<host>:<port>` string — explicit bind (same as `--http`); a
  non-loopback address is served behind the peer gate.
- Empty / unset — no effect; falls through to next priority level.

### Durable tailnet exposure via launchd (macOS)

Add `TRUSTY_CONSOLE_BIND=tailscale` to the launchd plist so the env var is
present on every restart:

```xml
<key>EnvironmentVariables</key>
<dict>
    <key>TRUSTY_CONSOLE_BIND</key>
    <string>tailscale</string>
</dict>
```

Or pass the flag directly in `ProgramArguments`:

```xml
<key>ProgramArguments</key>
<array>
    <string>/Users/you/.cargo/bin/trusty-console</string>
    <string>serve</string>
    <string>--tailscale</string>
</array>
```

Either approach survives reboots without manual intervention.

### CORS

The server sets `CorsLayer::permissive()` (wildcard `*` on all origins). This
is intentional for a local developer dashboard and does not change with
`--tailscale`.

## Assistants

The Trusty Assistants page is mounted at `/tools/assistants/`
(`http://127.0.0.1:7788/tools/assistants/` on this machine,
`http://100.x.y.z:7788/tools/assistants/` from a tailnet device). It lists the
instances `ta list` names, shows each one's history oldest first, and asks a
question of a running instance.

There is no login. The page and its `/api/console/assistants` routes are
served only on the loopback listener and the tailnet-gated listener; the peer
gate above is the only access control on the instance list.
An ask also needs the console's own `Origin`, which the browser sends.

Every configuration route (`{id}/project`, `{id}/search-indexes`,
`{id}/skills`, `{id}/sign-ins`, `settings/profile`, `settings/projects`), the
memory browser (`{id}/memory`, `{id}/memory/{drawer_id}`), the histories
(`{id}/turns`, `{id}/handoffs`) and the plan list (`{id}/plans`) also apply the
owner rule, to reads as to writes. On the tailnet listener the request must
come from the configured owner's login. On loopback it needs the console's own
`Origin`; a console page's `GET`, on which the browser sends none, needs the
header `X-TA-Console-Read: 1` instead. That header does not count behind
`tailscale serve` or another proxy, nor for a write, so the page shows the
histories on loopback and to the owner on the tailnet listener only.

The memory browser is read only and shows the assistant's own palace, at most
200 drawers, without retired drawers and without the `prompts` room or any captured prompt:

| Answer | Meaning |
|---|---|
| `200`, `state` `ok`, `truncated` or `empty` | all drawers; the first 200 of more; none saved |
| `404` `palace_missing` | the palace does not exist yet; the first save creates it |
| `404` `not_found` | no such drawer in this assistant's memory |
| `409` `palace_refused` | the palace is the supervisor's or another assistant's, or that could not be checked |
| `503` `unavailable` | trusty-memory did not answer in full |
| `504` `timeout` | trusty-memory was too slow |

The console never starts an assistant. When no ask daemon serves an
instance, an ask answers `503` and the page shows the hint verbatim: run
`ta ask-daemon <id>` in a terminal and leave it running.

To try the page against a throwaway, seeded instance on the offline echo
model, with no credentials and none of your real assistant homes:

```bash
cargo build -p trusty-console -p trusty-assistants
scripts/sandbox_assistants_console.sh \
  --console-bin <target-dir>/debug/trusty-console --ta-bin <target-dir>/debug/ta
# open http://127.0.0.1:17891/tools/assistants/
scripts/sandbox_assistants_console_selftest.sh   # the same pair, checked with curl
```

`<target-dir>` is your `$CARGO_TARGET_DIR` (or `target/`). The script prints
its sandbox directory; `--stop-daemon <dir>` stops only the assistant, so the
page shows the `503` hint, and `--stop <dir>` or Ctrl-C stops both.

### Contacts routes

`POST /api/console/assistants/settings/contacts/{state,preview,apply,undo}` hands its
JSON body, at most 8 MiB, to `ta okg import-contacts` on stdin and serves the
counts it prints; the trusty-assistants README says what each does. `ta` picks
the assistant from the assistants' own settings. These routes answer only a
request made on this Mac with the console's own `Origin`: the tailnet listener,
`tailscale serve` and any other proxy get `403`, the owner's login too. One
request runs at a time (`429 busy`), for at most 240 s. A refusal is
`{"error": <text>, "kind": <kind>}`. No contact reaches the log.

### Knowledge tree routes

`POST /api/console/assistants/{id}/okg/<read>` reads one assistant's knowledge
tree through `ta okg <read> --json` and changes nothing. The same owner rule
applies. The reads are `POST` because a query, a type and an entry id are your
content, and a request path is logged. The body is a JSON object of at most
8 KiB:

| `<read>` | Own fields | Answer |
|---|---|---|
| `types` | | the entity types with their counts |
| `list` | `type`, optional | the entries by title |
| `suggest` | `query` | typeahead: entries with a title word starting so |
| `search` | `query` | entries holding every word, with the passage found |
| `neighbours` | `id` | the relations of one entry, both ways |
| `show` | `id` | one whole entry: properties, text, relations |

Each also takes `limit` (1 to 200; 50 without it, 10 for `suggest`) and
`cursor`, the `next_cursor` of the answer before. A query is at most 256
characters, a type or id 1,024. `-V` and `--version` alone are refused.

```text
POST /api/console/assistants/izzie/okg/search   {"query": "harbour fees", "limit": 20}

200 {"version": 1, "command": "search", "instance": "izzie",
     "total": 41, "limit": 20, "next_cursor": "20.0123456789abcdef",
     "skipped": {"total": 0, "reasons": {}},
     "items": [{"id": …, "title": …, "type": …, …}]}
```

The answer is `ta`'s own, at most 1 MiB; `next_cursor` is `null` on the last
page. `neighbours` adds `entry`. `show` has `entry`, `properties`, `body`,
`links` and `skipped` instead of `items`; its `next_cursor` asks for the next
piece of a long text, and its `limit` counts the relations.

A refusal is `{"error": <text>, "kind": <kind>, "instance": <id>}`:

| Status | `kind` | Meaning |
|---|---|---|
| 400 | `invalid_input` | a field is missing, unknown or over its limit |
| 404 | `not_found` | no such entry |
| 409 | `ambiguous` | several entries have this name; send an id |
| 409 | `changed` | the cursor does not fit any more; start at the first page |
| 409 | `superseded` | a newer `suggest` took over; if this is still your newest request, send it again after a short pause |
| 413 | `too_large` | the body is over 8 KiB |
| 429 | `busy` | two other reads are running; try again |
| 500 | `unreadable` | the tree, or the one entry asked for, is damaged or cannot be read; a retry does not help |
| 502 | `ta_failed` | `ta` crashed or its answer is not usable |
| 503 | `ta_missing`, `ta_outdated` | no `ta`, or one without these reads: update it |
| 504 | `timeout` | `ta` ran for 20 s and was stopped |

A bad or unlisted assistant is `400` or `404`, and a request the owner rule
refuses `403`; these three carry `error` only.

One `suggest` runs at a time in the whole console: a newer one stops the older
one. The other reads run two at a time. A read whose client goes away is
stopped. No query, type, entry id or title is logged.

## Building the UI

The Svelte SPA is built automatically by `build.rs` when `pnpm` is on PATH.
To skip the UI build (CI, no Node):

```bash
SKIP_UI_BUILD=1 cargo build -p trusty-console
```

A vanilla-JS placeholder (`ui/dist/index.html`) is committed to the repo so the
binary always embeds a working UI even without a Node build step.
