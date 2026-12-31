# Live check: owner chat approval (#12975, #13321)

Run this once after the release that carries #13321 is installed. It shows
on the installed console and assistant daemon what the unit tests show with
fakes: the owner's chat reaches the assistant as `chat_owner`, a `yes` in that
chat grants a gated write (a mail, an invite copy, a calendar event, a file
save, a Workspace edit, a memory change) once with no Touch ID prompt, and
every other path grants nothing. A `chat_owner` grant seals no proof; its
`consumed` line in `stores/write_approvals.jsonl` holds
`"session":{"origin":"chat_owner","evidence":"console_owner_flag"}`.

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

- A desk slot at the Studio, about 20 minutes. No step shows a Touch ID
  prompt; a prompt in L4 to L6 fails the step.
- A phone (or a browser on another tailnet node) for L2 to L6.

## L0: preconditions (read-only)

```bash
INSTANCE=uat
CONSOLE_LOG="$HOME/.trusty-console/logs/stderr.log"

ta --version
trusty-console --version
ta status "$INSTANCE"                        # running; protocol 1 to 5
grep -nE 'owner_login|owner_token_file' ~/.trusty-tools/trusty-console/config.yaml
OWNER_TOKEN_FILE="<the owner_token_file path printed above>"
INSTANCE_LOG="<trusty-agents data dir>/trusty-agents-$INSTANCE.log"
stat -f '%Lp %N' "$OWNER_TOKEN_FILE"         # 600
ls -l "$INSTANCE_LOG"                        # exists
tailscale ip -4                              # the Mac's tailnet IPv4
tailscale whois "$(tailscale ip -4)"         # the owner login; no tags
lsof -nP -iTCP:7788 -sTCP:LISTEN             # loopback and tailnet IP
pgrep -fl 'chat.*--owner-token-file'         # the gateway runs with the token file
```

Write `~` in the `owner_token_file` path as `$HOME`. Record the versions,
the whois output (login and tags only) and `INSTANCE_LOG`. Stop if any line
differs from the comment beside it.

## Steps

| Step | Action | Expected result | Shows |
|---|---|---|---|
| L1 | Loopback ask carrying the owner token (command below) | reply `"owner": false`; console line `listener="loopback"` `owner=false` `owner_token="not_checked"`; no write tool offered in the turn | a loopback ask is never the owner's |
| L2 | From the phone, through the gateway, ask a plain question | reply `owner: true`; console line `listener="tailnet"` `owner=true` `owner_token="accepted"`; the last `ask turn timing` line in the instance log has `origin=chat_owner` (command below); gateway stderr has no `owner route: no tailnet ip` | the daemon ran the turn as the owner's |
| L3 | From the phone, ask for the gated write; note the proposal id | a `wa-` id; instance log has `ta::owner_audit` `event="propose"` `origin="chat_owner"`; the window key is `ta-ask:uat:thr_...` | the proposal runs on the owner thread |
| L4 | Reply `yes <wa-id>` | no prompt at the Studio; the write runs once; instance log has `event="grant"` `origin="chat_owner"` `via="session"`; a second `yes <wa-id>` is refused as used | chat yes grant, audit line |
| L5 | Propose a second write; send another message, then reply `yes <wa-id>` | refused ("not a single yes"); the write does not run; no `grant` line | the yes must follow the question directly |
| L6 | From the phone, propose a third write and note its `wa-` id; send `yes <that id>` through the loopback listener (command below); then reply `yes <that id>` from the phone | the loopback `yes`: console line `owner=false`, no `event="grant"` line, the write does not run; the phone `yes` then grants it (`event="grant"` `via="session"` for that id) | a non-owner yes grants nothing and leaves the id pending |
| L7 | If a `pa-` action exists, reply `yes <pa-id>` in chat | refused; only `ta approve` runs it | `pa-` scope unchanged |

L4 note: `via="touch_id"` now appears only for a kind outside the chat-yes
list, which no shipped tool proposes; seeing it in L4 fails the step.

L1 command. The token goes from the file into the header on curl's stdin
(`printf` is a shell builtin), so it is in no process's argument list and
nothing prints it:

```bash
printf 'X-TA-Owner-Token: %s\n' "$(tr -d '\n' < "$OWNER_TOKEN_FILE")" |
  curl -sS -X POST "http://127.0.0.1:7788/api/console/assistants/$INSTANCE/ask" \
    -H @- -H 'origin: http://127.0.0.1:7788' -H 'content-type: application/json' \
    -d '{"question":"what time is it?"}'
grep -F 'assistants: ask' "$CONSOLE_LOG" | tail -n 1
```

L2 turn origin. The daemon writes one timing line per turn; the last one is
the phone's turn and must read `origin=chat_owner`. A turn run as `chat` or
`cli` reads `origin=chat` or `origin=cli` and fails the step:

```bash
grep -F "ask turn timing: instance=$INSTANCE " "$INSTANCE_LOG" | tail -n 1
```

L6 loopback yes: the L1 command with the question replaced by `yes <wa-id>`,
then the console line and the audit lines:

```bash
printf 'X-TA-Owner-Token: %s\n' "$(tr -d '\n' < "$OWNER_TOKEN_FILE")" |
  curl -sS -X POST "http://127.0.0.1:7788/api/console/assistants/$INSTANCE/ask" \
    -H @- -H 'origin: http://127.0.0.1:7788' -H 'content-type: application/json' \
    -d '{"question":"yes <wa-id>"}'
grep -F 'assistants: ask' "$CONSOLE_LOG" | tail -n 1
grep -F 'ta::owner_audit' "$INSTANCE_LOG" | tail -n 2
```

L3 to L6 audit lines (`INSTANCE_LOG` is set in L0):

```bash
grep -F 'ta::owner_audit' "$INSTANCE_LOG" | tail -n 5
```

## If a step fails

- L4 shows a Touch ID prompt or a Keychain password dialog: the installed
  daemon predates #13321. Restart the ask daemon after the install and run L4
  again.
- L2 shows `owner: false`: stop. Record the console line and the
  `tailscale whois` output. The console did not identify the Mac's own
  tailnet node as the owner; that is a console change in a new pull request,
  not a retry.

## Record

Post in the issue comment that closes #12975: the release versions, the exact
commands run, the console and gateway lines, the L2 `ask turn timing` line
and the `ta::owner_audit` lines.
Leave out the token and the question text.
The issue is public: before posting, replace the `peer_login` and `peer_node`
values in each console line, and the login and node name in any
`tailscale whois` output, with `<redacted>`.
