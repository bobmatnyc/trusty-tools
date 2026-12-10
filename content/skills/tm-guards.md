---
name: tm-guards
description: What to do when a trusty-mpm guard refuses a call the PM believes is a false positive — the PM reports it verbatim to the Architect; the Architect diagnoses it, picks the narrowest rule key (or files an issue for one), records it, applies it in the operator config, verifies, and switches it back on with tm doctor. Also lists the other guard switches and their gaps.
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
who changes the guard for a false positive.

## 1. PM: report the refusal

When a refusal looks like a false positive, send the Architect:

- the rule id and rule from the `[policy …]` tag;
- the exact command or tool call, verbatim;
- why it reads no credential: which files and values it touches.

Then stop that step. Do not wrap, script or reroute the refused command
(ruling 263). Do not edit any config file. The narrow 2026-09-26 exception
stays: prose a guard refuses inline may go through the Write tool and
`--body-file`.

## 2. Architect: diagnose

Confirm three things before any switch:

1. The rule id that refused, from the tag.
2. The command, as the PM sent it.
3. Proof that no credential is read: name each file and value the command
   touches. A command that prints a credential, dumps a process or pod
   environment, or reads a `.env`, key or launchd plist is not a false
   positive. With `secrets = false` the guard no longer sees such a read in
   a script body (§9), so read the body yourself.

To reproduce a refusal without running anything, feed the call to the hook:
`printf '%s' '<PreToolUse JSON>' | tm hook --pm-guard`. Output with
`"deny"` is a refusal; empty output is an allow.

## 3. Architect: pick the narrowest key

Use a `[pm_guard.rules]` key only when it covers the refusal. Today there is
one key, `secrets`. With `secrets = false`:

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

If no key covers the refusal, do not switch off the whole guard. File or
update an issue asking for a new key, with the refused command as the cited
false positive.

## 4. Architect: record

Before applying, write a relay to the PM and a palace note with:

- the key and its value;
- the scope: host-wide, every session on the host;
- the reason: the refusal it answers;
- the cited case: the command and rule id;
- the expiry: when it is switched back on.

## 5. Architect: apply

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

The key takes effect on the next tool call; no relaunch. Run `tm doctor`.
The `pm_guard` row reads `Warn`:

```text
pm-guard enabled — launches write the `hook --pm-guard` PreToolUse entry; [pm_guard.rules] secrets = false switches off GP-007 secret-file-read (in a script the Bash command runs, only: a secret-file name in its body, a body the guard cannot read or parse, a script path computed at run time. Still on: credential print, nested read and env dump, launchd plist (inline and in a script body), a secret file the command itself names, and the Read-tool check); GP-056 computed-command (the whole check: a computed command word in an sh -c, bash -c or eval string. GP-007's credential-print and launchd-plist checks stay on); a key takes effect on the next tool call
```

A misspelt key is named as `unknown key(s) under [pm_guard.rules], ignored`.
A missing key, a non-boolean value or a file that does not parse leaves
every check on.

## 6. Architect: verify

With the hook probe from section 2:

1. The PM's refused call now allows, and the PM's work proceeds.
2. The checks that stay on still refuse a real case: a credential print
   (`security find-generic-password -s <svc> -w`) and a `Read` of `.env`.

## 7. Architect: switch it back on

Delete the line or set `secrets = true`. Run `tm doctor`: the row reads
`Ok`. Probe the original real GP-007 case (a script whose body reads
`.env`): it refuses again. Close the palace note.

## 8. Other switches

Narrowest first. The `[pm_guard.rules]` key above is narrower than all of them.

| Switch | Where | Scope | Takes effect | Logged by code | Back on |
|---|---|---|---|---|---|
| per-process env var (below) | the one command's environment | one gate | that process | no | unset it |
| `TRUSTY_MPM_DISABLE_HOOKS=1` | the session's environment | every pm-guard rule that is not absolute; the absolute floors still run first | that process | no | unset it |
| `[pm_guard] enabled = false` | `~/.trusty-mpm/config.toml` | the whole `--pm-guard` hook, host-wide, absolute floors included; the only switch that removes them | next session launch | `tm doctor` row warns | remove it, relaunch |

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

## 9. Known gaps

- A rule key is host-wide: it applies to every session on the host. There is
  no per-session scope.
- A key has no expiry and no code-side log. The palace note is the only
  record; `tm doctor` shows only that a key is off now.
- With `secrets = false`, a script body the guard cannot read is not judged
  at all, so a credential print inside it is not seen.
- With `secrets = false`, a readable script body that names and reads a secret
  file (for example `.env` or `keys/app.pem`) is not refused. Only an inline
  command that names the file (`cat ./.env`, `cat 'keys/app.pem'`) stays refused.
