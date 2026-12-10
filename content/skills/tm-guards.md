---
name: tm-guards
description: What to do when a trusty-mpm guard refuses a call — report it verbatim to the Architect first, then the guard switches from narrowest to widest, which checks have no switch, who may switch, what to record, and how to switch one rule off, confirm it with tm doctor, and switch it back on.
user-invocable: true
metadata:
  version: "0.1.0"
category: pm-reference
tags: [pm-guard, guards, refusal, switches, doctor, pm-required]
effort: low
---

# tm guards — refusals and switches

A guard refusal ends with `[policy <id> <rule>; source: <source>]`. The
policy table is `docs/reference/guard-policies.md`.

## 1. Report the refusal first

Report the refusal text verbatim to the Architect. Do not wrap, script or
reroute a refused command to get it past the guard (ruling 263). The narrow
2026-09-26 exception stays: prose that a guard refuses inline may go through
the Write tool and `--body-file`.

## 2. Switches, narrowest first

| Order | Switch | Where | Scope | Takes effect | Logged by code |
|---|---|---|---|---|---|
| 1 | `[pm_guard.rules] <key> = false` | `~/.trusty-mpm/config.toml` | the checks one key names | next tool call | `tm doctor` warns per key off |
| 2 | per-process env var | the one command's environment | one gate | that process | no |
| 3 | `[pm_guard] enabled = false` | `~/.trusty-mpm/config.toml` | the whole `--pm-guard` hook, host-wide, hard floors included | next session launch | `tm doctor` row warns |
| 4 | `TRUSTY_MPM_DISABLE_HOOKS=1` | the session's environment | every hook; emergency only | that process | no |

**Rule keys (1).** Today there is one key, `secrets`. With `secrets = false`:

- Off: every Bash-command check of GP-007 `secret-file-read` (a named secret
  file, a credential print, a pod/launchd/pm2 env dump, a launchd env plist,
  a computed or substituted read, a script body that reads a secret), and all
  of GP-056 `computed-command`. This holds under the bypass variables too.
- Still on: a `Read`-tool open of `.env` or another secret file, GP-016,
  GP-008, GP-009, GP-006 and GP-005.
- Only the operator file is read; a project `.trusty-mpm.toml` grants
  nothing. A missing key, or a file that does not parse, leaves the checks on.

The current key list is the "Rule keys" section of `guard-policies.md`.

**Per-process env vars (2)**, each for one gate:

| Variable | Gate it opens |
|---|---|
| `TM_ALLOW_CROSS_BRANCH_PUSH=1` | the pre-push cross-branch guard |
| `TRUSTY_MPM_ALLOW_STALE_INSTALL=1` | `tm reinstall` from a source behind `origin/main` |
| `TRUSTY_MPM_ALLOW_HOST_STATE=1` | host tmux and process table from a sandboxed `$HOME` |
| `TRUSTY_MPM_ALLOW_MCP_SPAWN=1` | the daemon's MCP spawn gate |
| `TRUSTY_MPM_PM_UNRESTRICTED=1` | every pm-guard rule that is not absolute |

## 3. Checks with no switch

These hold under every env var. Only `[pm_guard] enabled = false` lifts the
`--pm-guard` ones:

- GP-005 `destructive-delete`, GP-006 `trust-anchor-write`, GP-013
  `fleet-relaunch`, GP-054 `live-root-removal`, GP-008 and GP-009 (kuzu).
- GP-007 for a `Read` of a secret file. Its Bash checks and GP-056 have the
  `secrets` key.
- The egress guard (`tm hook --egress-guard`) and the shadow guard
  (`tm hook --pm-guard-shadow`); `enabled = false` does not remove them.

## 4. Who switches

The owner or the operator, relayed by the Architect. A PM never switches a
guard off for itself, and never sets an env var from section 2 unless its
brief names that variable.

## 5. Record every switch

Most switches leave no log in code. Only the `tm doctor` `pm_guard` row
shows `enabled = false` and each rule key that is off. So each switch needs:

- the Architect's relay of the owner or operator decision, and
- a palace note naming the key or variable, the scope, the reason (the
  refusal it answers) and the expiry.

Code-side logging of switches is a known gap.

## 6. Switch one rule off, confirm, switch it back on

1. Add the key to the operator config:

   ```toml
   [pm_guard.rules]
   secrets = false
   ```

2. Run `tm doctor`. The `pm_guard` row reads `Warn` and names
   `[pm_guard.rules] secrets = false` with the checks it switches off. An
   unknown key is named as ignored; fix the spelling.
3. The next tool call runs without those checks. No relaunch is needed.
4. To switch it back on, delete the line or set it to `true`. Run `tm doctor`
   again: the row reads `Ok`. Close the palace note.

For an env var, unset it; for `enabled = false`, remove it and relaunch the
session.
