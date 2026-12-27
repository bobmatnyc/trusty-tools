---
name: tm-guards
description: What to do when a trusty-mpm guard refuses a call the PM believes is a false positive — the PM reports it verbatim to the Architect; the Architect may switch off a declared rule key itself under an eight-step flow (confirm, pick, record, apply, tm doctor, verify, report to the owner, switch back on). Also lists the other guard switches, which stay an owner action, and their gaps.
user-invocable: true
metadata:
  version: "0.1.0"
category: pm-reference
tags: [pm-guard, guards, refusal, false-positive, switches, doctor, architect, pm-required]
effort: low
---

# tm guards — false positives and switches

A guard refusal ends with `[policy <id> <rule>; source: <source>]`. The
policy table, with its "Rule keys" section, is
`docs/reference/guard-policies.md`. The Architect manages PMs and is the one
who may switch a declared rule key for a false positive, under §2.

## 1. PM: report the refusal

When a refusal looks like a false positive, send the Architect:

- the rule id and rule from the `[policy …]` tag;
- the exact command or tool call, verbatim;
- why it reads no credential: which files and values it touches.

Then stop that step. Do not wrap, script or reroute the refused command
(ruling 263). Do not edit any config file. The narrow 2026-09-26 exception
stays: prose a guard refuses inline may go through the Write tool and
`--body-file`.

## 2. Architect: the declared-key flow

The Architect may switch off any declared rule key itself once it confirms a
false positive. It tells the owner in the same pass and switches the key back
on when the fix ships. No owner decision is needed before the switch. The
flow has eight steps. Do them in order.

1. **Confirm.** Name the rule id from the `[policy …]` tag, the exact command
   as the PM sent it, and proof that no credential is read: each file and
   value the command touches. A command that prints a credential, dumps a
   process or pod environment, or reads a `.env`, key or launchd plist is not
   a false positive. With `secrets = false` the guard no longer sees such a
   read in a script body (§6), so read the body yourself.
2. **Pick the narrowest declared key.** Today the only one is `secrets`
   (§3). If no declared key covers the case, switch nothing off. File or
   update an issue for a new key, with the refused command as the cited false
   positive.
3. **Record.** Send the PM an Architect relay and write a palace note with:
   the key and its value; the scope (host-wide, every session on the host);
   the reason (the refusal it answers); the cited case (the command and rule
   id); the expiry (until the fix ships, or a date).
4. **Apply.** Set `[pm_guard.rules] secrets = false` in
   `~/.trusty-mpm/config.toml` (§4). This is the Architect main thread with a
   presence grant.
5. **Run `tm doctor`.** The `pm_guard` row reads `Warn` (§4).
6. **Verify.** The PM's refused call now allows and the PM's work proceeds.
   The checks that stay on still refuse a real case: a credential print
   (`security find-generic-password -s <svc> -w`) and a `Read` of `.env`.
7. **Report to the owner** in the same pass: key, scope, reason, cited case,
   and when it goes back on.
8. **Switch the key back on when the fix ships.** Delete the line or set
   `secrets = true`. Run `tm doctor`: the row reads `Ok`. Probe the original
   real GP-007 case (a script whose body reads `.env`): it refuses again.
   Close the palace note.

To reproduce a refusal without running anything, feed the call to the hook:
`printf '%s' '<PreToolUse JSON>' | tm hook --pm-guard`. Output with
`"deny"` is a refusal; empty output is an allow.

## 3. What `secrets = false` changes

Use a `[pm_guard.rules]` key only when it covers the refusal. With
`secrets = false`:

- **Off:** GP-007 `secret-file-read` in a script the Bash command runs, and
  only these checks: a secret-file name in the script body (for example
  Python varargs `*a` read as a glob), a body the guard cannot read or
  parse, and a script path computed at run time. All of GP-056
  `computed-command` (a computed command word in `sh -c`, `bash -c` or
  `eval`).
- **Still on:** the credential-print, nested-read/env-dump and launchd-plist
  checks, inline and in a script body; a secret file the command itself
  names (`cat .env`); a `Read`-tool open of a secret file; every other policy in
  `guard-policies.md`.

## 4. Apply and `tm doctor`

Add the key to the operator file `~/.trusty-mpm/config.toml`. A project
`.trusty-mpm.toml` grants nothing.

```toml
[pm_guard.rules]
secrets = false
```

This file is a GP-006 trust anchor. Only the Architect's main thread may
write it, and only with a live presence grant; without one the write is
refused with the `tm presence local` remedy. No PM, agent or subagent may
write it, under any bypass.

The key takes effect on the next tool call; no relaunch. The `pm_guard` row
of `tm doctor` reads `Warn`:

```text
pm-guard enabled — launches write the `hook --pm-guard` PreToolUse entry; [pm_guard.rules] secrets = false switches off GP-007 secret-file-read (in a script the Bash command runs, only: a secret-file name in its body, a body the guard cannot read or parse, a script path computed at run time. Still on: credential print, nested read and env dump, launchd plist (inline and in a script body), a secret file the command itself names, and the Read-tool check); GP-056 computed-command (the whole check: a computed command word in an sh -c, bash -c or eval string. GP-007's credential-print and launchd-plist checks stay on); a key takes effect on the next tool call
```

A misspelt key is named as `unknown key(s) under [pm_guard.rules], ignored`.
A missing key, a non-boolean value or a file that does not parse leaves
every check on.

## 5. Who switches, and other switches

Who switches: the Architect, for declared `[pm_guard.rules]` keys only, under
the flow in §2. Nothing else is the Architect's to switch. A whole guard
(`[pm_guard] enabled = false`), an undeclared rule and every env bypass below
stay an owner action.

Narrowest first. The `[pm_guard.rules]` key above is narrower than all of them.

| Switch | Where | Scope | Takes effect | Logged by code | Back on |
|---|---|---|---|---|---|
| per-process env var (below) | the one command's environment | one gate | that process | no | unset it |
| `TRUSTY_MPM_DISABLE_HOOKS=1` | the session's environment | every pm-guard rule that is not absolute; the absolute floors still run first | that process | no | unset it |
| `[pm_guard] enabled = false` | `~/.trusty-mpm/config.toml` | the whole `--pm-guard` hook, host-wide, absolute floors included; the only switch that removes them. The kill of the shared tmux server, or of all its other sessions, stays refused (GP-050, below) | next session launch | `tm doctor` row warns | remove it, relaunch |

| Variable | Gate it opens |
|---|---|
| `TM_ALLOW_CROSS_BRANCH_PUSH=1` | the pre-push cross-branch guard |
| `TRUSTY_MPM_ALLOW_STALE_INSTALL=1` | `tm reinstall` from a source behind `origin/main` |
| `TRUSTY_MPM_ALLOW_HOST_STATE=1` | host tmux and process table from a sandboxed `$HOME` |
| `TRUSTY_MPM_ALLOW_MCP_SPAWN=1` | the daemon's MCP spawn gate |
| `TRUSTY_MPM_PM_UNRESTRICTED=1` | every pm-guard rule that is not absolute |

A PM sets one of these only when its brief names that variable. Which rules
are absolute is the Absolute column of `docs/reference/guard-policies.md`;
those hold under `TRUSTY_MPM_PM_UNRESTRICTED` and `TRUSTY_MPM_DISABLE_HOOKS`.
The egress guard and the shadow guard have no switch.

The egress guard also holds one pm-guard rule while `[pm_guard] enabled = false`
(#14510): a call that ends the shared tmux server, or all its other sessions
(`kill-session -a`), is refused, typed or in a script the call runs. No switch
turns that off. To end one session, name it: `tmux kill-session -t =<name>`. The
rules on such a named kill and every other pm-guard rule stay off with the setting.

## 6. Known gaps

- The shared-server rule (GP-050) refuses a script only for a kill the script
  is shown to aim at the shared server. Its limits; "logged" means the call
  runs and leaves a line in `pm-guard-would-refuse.jsonl`:
  - It follows scripts that run scripts, up to 4 deep, 32 per call and 256 KiB
    each. A script past a limit, missing, unreadable, or at a path computed at
    run time is only logged.
  - A script written from a here-document and run in the same call is refused
    when the call runs the file it wrote, by path or through a shell. It is
    only logged when the call runs it under another name (`mv`), through a
    pipe (`cat k.sh | sh`) or from another script.
  - Such a script is refused also when it ends only its own private server by
    process id or by a pattern (`kill "$(tmux -S "$S" ... '#{pid}')"`).
    Write the script in one call and run it in the next: then it runs.
  - A here-document message that quotes a signal kill is still refused when the
    command line it starts on names a shell (`-m "fix(bash): ..."`).
  - A typed `trap` string with a signal kill (`pkill`, `killall`, `kill`) is
    not judged.
  - A script that names the shared socket through a command substitution
    (`-S "/tmp/tmux-$(id -u)/default"`), or a variable it does not set to a
    plain path, is only logged.
  - An `-a` of `kill-session` that comes after a target from an unquoted
    substitution with a pipe or `;` in it is not seen.
  - A kill in a Python or other non-shell script is only logged.
  - A kill of a bare variable (`kill "$P"`) with no mention of tmux leaves no
    log line.
- `[pm_guard] enabled` switched on while a session runs leaves that session
  without GP-050 until its next launch.
- A rule key is host-wide: it applies to every session on the host. There is
  no per-session scope.
- A key has no expiry and no code-side log. The palace note is the only
  record; `tm doctor` shows only that a key is off now.
- With `secrets = false`, a script body the guard cannot read is not judged
  at all, so a credential print inside it is not seen.
- With `secrets = false`, a readable script body that names and reads a secret
  file (for example `.env` or `keys/app.pem`) is not refused. Only an inline
  command that names the file (`cat ./.env`, `cat 'keys/app.pem'`) stays refused.
