# Live check: owner chat approval with Touch ID (#12975)

Run this once after the release that carries #12975 is installed. It shows
on the installed console and assistant daemon what the unit tests show with
fakes: the owner's chat reaches the assistant as `chat_owner`, a `yes` in that
chat grants a gated write only after Touch ID at this Mac, and every other
path grants nothing.

The sandbox launchers (`scripts/sandbox_assistants_ask.sh`,
`scripts/sandbox_assistants_console.sh`) run under `env -i` and hide the
Keychain, so they cannot show the Touch ID prompt or the Keychain read. This
check uses the installed binaries instead.

## Rules

- Use a scratch instance (below, `uat`), never a real assistant's home.
- The gated write must have no outbound effect: a gated category save or a
  Workspace edit of a scratch file. Never `send_email`.
- Do not print the owner token. The commands below read it from its file
  into the request header and never echo it.
- Every step is read-only except the scratch instance's own write.

## Who is needed

- A desk slot at the Studio, screen unlocked, about 30 minutes: L4 and L5
  each show one Touch ID prompt (one approve, one cancel).
- A phone (or a browser on another tailnet node) for L2 to L5.

## L0: preconditions (read-only)

```bash
INSTANCE=uat
CONSOLE_LOG="$HOME/.trusty-console/logs/stderr.log"

ta --version
trusty-console --version
ta status "$INSTANCE"                        # running; protocol 1 to 5
grep -nE 'owner_login|owner_token_file' ~/.trusty-tools/trusty-console/config.yaml
stat -f '%Lp %N' "$OWNER_TOKEN_FILE"         # 600
tailscale ip -4                              # the Mac's tailnet IPv4
tailscale whois "$(tailscale ip -4)"         # the owner login; no tags
lsof -nP -iTCP:7788 -sTCP:LISTEN             # loopback and tailnet IP
pgrep -fl 'chat.*--owner-token-file'         # the gateway runs with the token file
```

Set `OWNER_TOKEN_FILE` to the `owner_token_file` path the config names.
Record the versions, the whois output (login and tags only) and the instance
daemon's log path. Stop if any line differs from the comment beside it.

## Steps

| Step | Action | Expected result | Shows |
|---|---|---|---|
| L1 | Loopback ask carrying the owner token (command below) | reply `"owner": false`; console line `listener=loopback owner=false owner_token=not_checked`; no write tool offered in the turn | a loopback ask is never the owner's |
| L2 | From the phone, through the gateway, ask a plain question | reply `owner: true`; console line `listener=tailnet owner=true owner_token=accepted`; the turns route shows origin `chat_owner`; gateway stderr has no `owner route: no tailnet ip` | the gateway reaches the owner path |
| L3 | From the phone, ask for the gated write; note the proposal id | a `wa-` id; instance log has `ta::owner_audit` `event=propose origin=chat_owner`; the window key is `ta-ask:uat:thr_...` | the proposal runs on the owner thread |
| L4 | Reply `yes <wa-id>`; answer Touch ID at the Studio | Touch ID prompt, no Keychain password dialog; the write runs once; instance log has `event=grant` `origin=chat_owner via=touch_id`; a second `yes <wa-id>` is refused as used | presence grant, audit line, silent key read |
| L5 | Propose a second write; reply `yes <wa-id>`; cancel the prompt | the reply names a refused presence ("propose again"); the write does not run; no `grant` line; a further `yes` does not grant | a declined presence refuses |
| L6 | Repeat L3 and L4 through the loopback listener | no prompt, no grant, no write | a non-owner yes grants nothing |
| L7 | If a `pa-` action exists, reply `yes <pa-id>` in chat | refused; only `ta approve` runs it | `pa-` scope unchanged |

L1 command (the token goes from the file into the header; nothing prints it):

```bash
curl -sS -X POST "http://127.0.0.1:7788/api/console/assistants/$INSTANCE/ask" \
  -H 'origin: http://127.0.0.1:7788' -H 'content-type: application/json' \
  -H "X-TA-Owner-Token: $(tr -d '\n' < "$OWNER_TOKEN_FILE")" \
  -d '{"question":"what time is it?"}'
grep -F 'assistants: ask' "$CONSOLE_LOG" | tail -n 1
```

L2 turn origin:

```bash
curl -sS "http://127.0.0.1:7788/api/console/assistants/$INSTANCE/turns?limit=1" \
  -H 'origin: http://127.0.0.1:7788'
```

L3 to L5 audit lines (`INSTANCE_LOG` is the path recorded in L0):

```bash
grep -F 'ta::owner_audit' "$INSTANCE_LOG" | tail -n 5
```

## If a step fails

- L4 shows a Keychain password dialog, or says no approval key exists: run
  `ta approve` once at the Mac to create the key, then run L4 again. The
  daemon never creates the key itself.
- L2 shows `owner: false`: stop. Record the console line and the
  `tailscale whois` output. The console did not identify the Mac's own
  tailnet node as the owner; that is a console change in a new pull request,
  not a retry.

## Record

Post in the issue comment that closes #12975: the release versions, the exact
commands run, the console and gateway lines, and the `ta::owner_audit` lines.
Leave out the token and the question text.
