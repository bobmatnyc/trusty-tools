# Trusty Mobile Gateway (Python prototype)

The public entry point for the Trusty Assistants phone app (#12453). It
listens on `127.0.0.1:47620` only. `tailscale serve` with Funnel exposes it.
It pairs a phone's P-256 key with the owner's Touch ID approval, checks a
signature on every request, and forwards allowed routes to the chat server
on `127.0.0.1:47617`.

| File | Role |
|---|---|
| `mobile_gateway.py` | Server, device store; CLI `serve`, `invite`, `pending`, `approve`, `revoke`, `devices`, `status`, `log` |
| `mobile_sessions.py` | Sessions: open, `/mobile/renew`, the 12 h sign-in cap, retire, 2 rows per phone (#13125). Same file as `assistants-app-native/NativeSession/mobile_sessions.py`; `test_session_parity.py` fails if the copies differ |
| `gateway.py` | Base request handler: route allowlist, size limits, forwarding; the sign-in cap clocks |
| `marin_speech.py` | Speech relay and its credential-scoped worker. Same rules as `assistants-app-native/NativeSession/marin_speech.py`; `test_session_parity.py` fails if they differ |
| `marin_usage.py` | Marin speech use per day and month, the signed `GET /api/speech/usage`, and the daily limit on new conversations (#14837); the same file as in `NativeSession`. The conversation routes are served by the `NativeSession` gateway only |
| `speech_pauses.py` | Where a spoken reply may pause, at most 200 times; the same file as in `NativeSession` |
| `spoken_numbers.py` | How the speech check reads simple numbers; the same file as in `NativeSession` |
| `approve.swift` | Touch ID helper that signs a pairing approval |
| `access_log.py` | Access log (M50) |

## Live copy

The running copy is not this directory. The owner's LaunchAgent runs it from
`~/Library/Application Support/Trusty Mobile Gateway/runtime`. That directory
also holds `enrollment.json` and `origin.txt`. Both are host data and never
belong in this repo.

## Speech stream (#14217)

`POST /api/speech` answers with one JSON object per line:

| Line | Meaning |
|---|---|
| `{"audio": "<base64>"}` | 24 kHz signed 16-bit PCM, in reading order |
| `{"skipped": n}` | n passages were left out at this place: the provider spoke other words twice |
| `{"done": true}` | End; every passage was spoken |
| `{"error": "<text>"}` | End; a passage was left out, or the synthesis failed. After a `skipped` line the passages behind it are still sent first |

A request that fails before any audio gets a 503. Each request that ends
without its complete audio writes one line `speech ended: reason=...` to
stderr, without text: `refused` (with `skipped=n`), `provider_error`,
`empty_audio`, `cut_stream`, `timed_out`, `client_closed`, `worker_failed`
and others.

### Voice controls

`POST /api/speech` takes `{"text": "...", "controls": {...}}`. Each control is
optional; without `controls` the speech is the same as before.

| Control | Values | Effect |
|---|---|---|
| `pace` | 0.80 to 1.20, steps of 0.05 | Playback speed, set once at the provider before the first passage |
| `pause_ms` | 0, 250, 500, 750, 1000 | Silence, as normal `audio` lines, after paragraphs and after sentences whose end is certain |
| `tone` | `today`, `warm`, `calm`, `cheerful`, `serious` | One fixed sentence added to the provider's instructions; not certain to be heard |

An unknown control or a bad value gets a 400 and the reason `bad_controls`,
before any speech work. If the provider does not confirm the pace, the request
fails with the reason `pace_refused`. `GET /api/speech/controls`, signed, names the
controls this service knows; an older service answers 404.

## Owner token (#13070)

The gateway adds `X-TA-Owner-Token` to every request it forwards to the chat
server. The value comes from `owner-token` in the state directory
(`~/Library/Application Support/Trusty Mobile Gateway/owner-token`, or
`<--state-dir>/owner-token`), read on each request. The file must be a
regular file with no group or other permission bit (`0600`) and hold 32 to
4096 visible ASCII characters; otherwise no header is sent. A header the
phone sends is never forwarded. The value is never logged.

ta-chat sends an ask that carries the valid token to the console's tailnet
listener (`<tailnet ip>:7788`), which treats it as the owner's ask only when
the token also matches the console's `assistants.owner_token_file`. Every
other request stays on the loopback console.

Setup, once, as the user that runs the gateway, ta-chat and the console:

```bash
F="$HOME/Library/Application Support/Trusty Mobile Gateway/owner-token"
(umask 077 && openssl rand -hex 32 > "$F")
chmod 600 "$F"
```

Then name the same file and the owner login in
`~/.trusty-tools/trusty-console/config.yaml`:

```yaml
assistants:
  owner_login: <owner-login>
  owner_token_file: "~/Library/Application Support/Trusty Mobile Gateway/owner-token"
```

ta-chat reads the same default path (`--owner-token-file`, or
`TA_OWNER_TOKEN_FILE`). Rotate by writing a new value to the file; nothing
needs a restart.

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
python3 -m unittest -v test_access_log test_owner_token
```

The tests run the gateway on an ephemeral loopback port against a fake chat
server, with a temp state directory and log path. They need the
`cryptography` package, as the gateway does.

## Deploy

1. Copy the `.py` and `.swift` files from this directory into the runtime
   directory above. Do not copy over `enrollment.json` or `origin.txt`.
2. The owner restarts the LaunchAgent.
