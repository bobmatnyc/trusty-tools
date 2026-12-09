# Trusty Mobile Gateway (Python prototype)

The public entry point for the Trusty Assistants phone app (#12453). It
listens on `127.0.0.1:47620` only. `tailscale serve` with Funnel exposes it.
It pairs a phone's P-256 key with the owner's Touch ID approval, checks a
signature on every request, and forwards allowed routes to the chat server
on `127.0.0.1:47617`.

| File | Role |
|---|---|
| `mobile_gateway.py` | Server, device store, sessions; CLI `serve`, `invite`, `pending`, `approve`, `revoke`, `devices`, `status`, `log` |
| `gateway.py` | Base request handler: route allowlist, size limits, forwarding |
| `marin_speech.py` | Speech relay and its credential-scoped worker |
| `approve.swift` | Touch ID helper that signs a pairing approval |
| `access_log.py` | Access log (M50) |

## Live copy

The running copy is not this directory. The owner's LaunchAgent runs it from
`~/Library/Application Support/Trusty Mobile Gateway/runtime`. That directory
also holds `enrollment.json` and `origin.txt`. Both are host data and never
belong in this repo.

## Access log

One JSON line per request, written after the response, to
`~/Library/Logs/Trusty Mobile Gateway/access.jsonl` (file 0600, directory
0700). Pass `--access-log <path>` to use another file.

Fields: `ts` (UTC), `src_ip`, `device` (12 hex of the device fingerprint),
`session` (8 hex of sha256 of the handle), `method`, `route`, `status`,
`latency_ms`, `bytes_in`, `bytes_out`, `action`, `auth_fail`.

- `src_ip` is the first `X-Forwarded-For` address only on a Funnel request
  (`Tailscale-Funnel-Request` present). Otherwise it is `tailnet` (proxied by
  `tailscale serve`) or `local`.
- `route` is a template. Only the assistant id stays; thread, turn and stream
  ids and attachment names become `{thread}`, `{turn}`, `{stream}`, `{name}`.
  An unknown path logs as `other`.
- `auth_fail` is one of `bad_sig`, `replay`, `expired`, `unknown_key`,
  `unknown_invite`, `size`, `malformed`, or null.
- Never logged: bodies, question or answer text, attachment names, tokens,
  invite tokens, signatures, nonces, session handles, query strings.

The file rotates when it is from an earlier UTC day or would pass 10 MB.
Rotated files are gzipped to `access-<stamp>.jsonl.gz` and deleted after 30
days. If a write fails, the request is unaffected and one line goes to
stderr (`service.log`).

Size bound: at most 300 MB in total (live file + rotated .gz), and nothing
older than 30 days; whichever limit is reached first. When the total would
pass 300 MB, the oldest rotated files go first. The limits are checked at
every rotation and once when the gateway starts. A rotation that fails
leaves no partial `.gz`; its uncompressed `access-<stamp>.jsonl` falls under
the same limits.

```
python3 -I mobile_gateway.py log --since 24h
```

## Tests

```
python3 -m unittest -v test_access_log
```

The tests run the gateway on an ephemeral loopback port against a fake chat
server, with a temp state directory and log path. They need the
`cryptography` package, as the gateway does.

## Deploy

1. Copy the `.py` and `.swift` files from this directory into the runtime
   directory above. Do not copy over `enrollment.json` or `origin.txt`.
2. The owner restarts the LaunchAgent.
