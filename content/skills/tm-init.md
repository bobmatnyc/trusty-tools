---
name: tm-init
description: Initialize or intelligently refresh a project for trusty-mpm — analyze the repo and scaffold or update CLAUDE.md (project instructions), register the project with the daemon, and offer update/context/catchup modes
user-invocable: true
metadata:
  version: "1.1.0"
category: pm-workflow
tags: [init, setup, scaffolding, claude-md, pm-recommended]
effort: medium
---

# /tm-init — Project Initialization & Refresh

Analyze the current repository and scaffold or intelligently update its
**project documentation** — primarily `CLAUDE.md` — then register the project
with the trusty-mpm daemon so it is tracked and resumable.

## What This Is NOT: Trusty Config Deployment

The trusty **config** — agents, skills, `INSTRUCTIONS.md`, `settings.json`,
output-style, and `.mcp.json` — is **not** the responsibility of this skill.
That config is deployed **automatically** every time trusty-mpm launches a
managed session, and can be (re)deployed to any directory on demand:

```bash
tm install            # (re)deploy the trusty config into the current directory
tm install --force    # overwrite existing config artifacts
```

So `/tm-init` never touches `.claude/agents/`, `.claude/skills/`,
`.claude/settings.json`, `INSTRUCTIONS.md`, the output style, or `.mcp.json`.
If a session is missing its config, run `tm install` (or just relaunch the
managed session) — not `/tm-init`.

## What `/tm-init` Actually Does

`/tm-init` focuses on **project** initialization and refresh:

1. **Analyze the repository** — languages, frameworks, build/test/lint
   commands, directory layout, entry points, and existing conventions.
2. **Scaffold or update `CLAUDE.md`** — the project-instructions file that
   tells any future session how to build, test, and navigate this repo. New
   projects get a fresh priority-ranked (🔴🟡🟢⚪) file; existing projects get a
   smart, non-destructive refresh that preserves custom sections. For a Rust
   project (`Cargo.toml` present — the same marker `rust-engineer` deploys
   on), this step also adds the **Build Performance** pointer described under
   "What Gets Written" below, so build-performance discipline is part of
   project setup rather than something reached only after a build already
   feels slow.
3. **Register the project** with the trusty-mpm daemon (`tm project init`) so it
   is tracked, listable, and resumable.
4. Optionally surface recent work context (`update` / `context` / `catchup`
   modes below).

## Usage

```
/tm-init [update|context|catchup] [message]
```

Examples:

```
/tm-init                # Auto-detect: create CLAUDE.md if missing, else offer a refresh
/tm-init update         # Refresh CLAUDE.md against recent repo activity
/tm-init context        # Deep git-history analysis of active work streams
/tm-init catchup        # Fast work-context digest via `tm session catchup`
```

## Modes

### (default) — Scaffold or Refresh

With no mode argument:

- **No `CLAUDE.md` present** → analyze the repo and scaffold a new one:
  project overview, single-path build/test/lint commands, key conventions,
  directory map, and priority-ranked instructions.
- **`CLAUDE.md` present** → offer an intelligent update: merge in newly
  discovered commands/conventions, archive stale guidance, and **preserve any
  custom sections** the operator has written. Always confirm before writing.

Register the project as part of either path:

```bash
tm project init            # register the cwd as a trusty-mpm project
tm project init --dir PATH # register a specific directory
tm project info            # show the current project's registered info + config
tm project list            # list all registered projects and their status
```

### `update` — Documentation Refresh

Re-derive build/test/lint commands and conventions from the current state of
the repo (recent commits, changed manifests, new tooling) and reconcile them
into `CLAUDE.md`. Non-destructive: custom sections are preserved, stale ones
archived, and every change is confirmed before writing.

### `context` — Deep Work-Stream Analysis

Analyze recent git history to surface active work streams, intent, risks, and
recommended next actions. Delegate the heavy analysis to the **research** agent
(via the Agent/Task tool) rather than doing it inline; present its digest.

### `catchup` — Fast Work-Context Digest

Map directly to the real CLI command, consistent with `/tm-session-resume`:

```bash
tm session catchup                       # this session's snapshot + live git status
tm session catchup --full                # full work-context digest, no watermark
tm session catchup --full --all-projects # also scan machine-wide registered projects
```

`catchup` prints the snapshot resolved for this session and the live
`git status` — instant, no LLM analysis (#9883). `--full` renders a unified,
newest-first work-context digest for the current project instead;
`--all-projects` needs `--full`. Present what it prints.

## What Gets Written

`/tm-init` only ever writes **project documentation** — never trusty config:

- ✅ `CLAUDE.md` — project instructions (created or smart-merged). The commit
  and PR footer comes from the `attribution` key tm writes into the provisioned
  Claude Code settings; never restate it in prose.
<!-- rule:tm-init/build-performance-section -->
- ✅ **Build Performance pointer (Rust projects only)** — when `Cargo.toml`
  exists at the project root, a scaffolded or refreshed `CLAUDE.md` MUST
  include a short **Build Performance** section, added at setup time instead
  of waiting for a build to feel slow first:
  - Point at the bundled `rust-build-performance` skill
    (`Skill(skill="rust-build-performance")`) for the day-to-day discipline —
    `cargo check` first, trim the dependency/feature graph, and protect
    incremental compilation.
  <!-- rule:tm-init/timings-baseline -->
  - Name `cargo build --timings` as the first concrete action for a new
    contributor: establish a measured baseline before assuming anything is
    slow or reaching for a shared-cache/compiler-flag fix.
  <!-- rule:tm-init/no-unmeasured-sccache-claim -->
  - **Never assert that `sccache` (or any other shared compilation cache)
    makes builds faster.** The skill's own §6 is explicit that for a
    workspace's own path/member crates — the common multi-worktree
    cold-build scenario — sccache under its default config gets **zero
    benefit**: cargo's dev profile builds those crates incrementally, and
    sccache cannot cache incremental compiler output. That is not a
    theoretical caveat; a forced path-crate recompile under an active
    sccache wrapper reproduces it directly (`Non-cacheable reasons:
    incremental`, 0 hits). The only lever for a cross-worktree hit on path
    crates is `CARGO_INCREMENTAL=0`, which trades away single-tree
    incremental speed to get it — name that tradeoff, but do not recommend
    making it; it is unmeasured and stays an explicit operator decision.
    Whether sccache's cache pays off on a workspace's EXTERNAL, non-path
    dependencies (the one case its mechanism is expected to help, since
    those build non-incrementally and identically across worktrees) is a
    separate, still-unquantified question — point at `sccache --show-stats`
    to measure a real hit rate on the target machine before treating that
    case as settled either. State any adoption as a measured, opt-in
    team/operator decision, never as a default every Rust project should
    turn on.
  Preserve this section on smart-merge, same as the attribution section
  above.
<!-- rule:tm-init/regression-timing -->
- ✅ **Regression timing** — `CLAUDE.md` carries this line: "The full
  regression runs on the exact release candidate commit before publishing, never
  per PR or ordinary batch. See `tm-workflow`, `references/test-scope.md`." For
  a project without versions, the line names when its regression runs; ask the
  owner. For a patch release of one package with no high-risk change (security,
  persisted state, process lifecycle, release tooling, a user interface, HTTP
  route or tool schema), complete green CI at the exact release commit counts as the full run. A patch
  release that has such a change is treated as a large release and needs the
  full run; a project may define more cases as large. A large release also
  runs the full set of ignored tests on that commit. A one-package patch release
  with no high-risk change need not run them; its release notes list that
  package's ignored tests that did not run. An internal test build
  (for internal testers only) is not a publish and needs no regression run.
- ✅ project registration under `.trusty-mpm/` (via `tm project init`)
- ❌ never `.claude/agents/`, `.claude/skills/`, `.claude/settings.json`,
  `INSTRUCTIONS.md`, output styles, or `.mcp.json` (those are `tm install`'s job)

Project-local trusty-mpm state (registration, sessions) lives under
`.trusty-mpm/` at the project root. Add `.trusty-mpm/sessions/` to `.gitignore`
(machine-local session snapshots); the registered `.trusty-mpm/config.toml` is
version-controllable and is never clobbered on re-`init`.

## Delegation

- **CLAUDE.md scaffold/refresh** → keep with the PM, or delegate the repo
  analysis to the **research** agent and the file write to an **engineer** agent
  for a large repo; confirm the result before writing.
- **`context` deep analysis** → **research** agent (structured analysis).
- **`catchup`** → direct CLI (`tm session catchup`), no delegation.

## Related

- `tm install` — (re)deploy the trusty **config** (agents/skills/settings/mcp);
  this is the config path `/tm-init` deliberately does not cover.
- `rust-build-performance` — the skill the Build Performance pointer (above)
  points to for a detected Rust project; also carried resident in
  `rust-engineer` and `tauri-engineer`'s own `skills:` frontmatter, so this
  pointer is a project-setup complement to that per-agent coverage, not a
  duplicate of it.
- `/tm-session-management` — session pause/resume policy, the auto-pause
  threshold, project-local `.trusty-mpm/sessions/` format, and worktree pruning.
- `/tm-session-pause` and `/tm-session-resume` — the focused pause/resume actions.
