---
name: trusty-tools
description: Architect skill, the trusty-tools reference. Load before answering any question about a trusty crate or binary (what it does, how to install, update or health-check it), and before reading or changing any trusty setting for the user. Holds one section per crate and the configuration map. Architect only.
user-invocable: true
metadata:
  version: "0.3.0"
category: monitoring
tags: [architect, trusty-tools, install, health, configuration]
effort: medium
---

# trusty-tools — What Each Crate Does and How to Configure It

The work divides in two. The installer does all deterministic installation:
binaries, assets, skills, default configuration, daemons and the Architect's
own files. You do the configuration and optimization that needs inference:
you choose and tune settings from what you learn about the user, the machine
and the projects.

Read the index, then load only the section a question needs. Every command
here exists in the current source; run `<command> --help` for the full flags.

## Index

Operations:

- Install the stack, a member, or an update: "Install and update".
- Check that the stack is healthy: "Health sweep".
- Read or change any setting: "Configuration map".

Crates (36 workspace packages):

- `tc-services`: library, Granola and Google Workspace adapters. "Libraries".
- `trusty-agents-common`: library, the agent-plugin surface. "Libraries".
- `trusty-analyze`: code-analysis sidecar daemon for trusty-search. "trusty-analyze".
- `trusty-architect`: the Architect's scheduler and helper binaries. "trusty-architect".
- `trusty-assistants`: the assistant core, binary `ta`. "trusty-assistants".
- `trusty-browser`: broker that lets agents drive a paired Chrome profile. "trusty-browser".
- `trusty-channels`: chat channel MCP servers and the route policy. "trusty-channels".
- `trusty-code`: per-project coding harness, binary `tcode`. "trusty-code".
- `trusty-code-gui`: desktop shell for `tcode`. "trusty-code-gui".
- `trusty-code-tui`: library, the terminal-UI seam of trusty-code. "Libraries".
- `trusty-common`: library, shared utilities and the credential store. "Libraries".
- `trusty-computer`: broker that lets agents drive one granted macOS app. "trusty-computer".
- `trusty-connectors`: Gmail and Google Docs adapters for `trusty-okf` import. "trusty-connectors".
- `trusty-console`: web console with one card per running service. "trusty-console".
- `trusty-crate-contracts`: test-only crate. "Libraries".
- `trusty-daemon-common`: library, broker-daemon plumbing. "Libraries".
- `trusty-delegation-guard`: library, delegation-guard wire types. "Libraries".
- `trusty-embedderd`: library, the embedding daemon built by trusty-search. "Libraries".
- `trusty-embedderd-py`: library, the opt-in Python embedding sidecar. "Libraries".
- `trusty-events`: the event bus daemon. "trusty-events".
- `trusty-filer`: library, local file organizer: plan, apply and undo inside granted folders. "Libraries".
- `trusty-gworkspace`: Google Workspace MCP server. "trusty-gworkspace".
- `trusty-installer`: the installer and control plane, binary `tctl`. "trusty-installer".
- `trusty-markdown`: converts local documents to Markdown. "trusty-markdown".
- `trusty-mcp`: library, shared MCP protocol primitives. "Libraries".
- `trusty-memory`: memory palace MCP server and daemon. "trusty-memory".
- `trusty-mpm`: the harness, binary `tm`. "trusty-mpm".
- `trusty-okf`: builds and imports OKF knowledge bundles. "trusty-okf".
- `trusty-progress`: library, progress display. "Libraries".
- `trusty-publish-guard`: contributor release-safety check. "trusty-publish-guard".
- `trusty-review`: LLM-backed PR and diff review. "trusty-review".
- `trusty-search`: machine-wide hybrid code search daemon. "trusty-search".
- `trusty-secrets`: project and owner secret storage. "trusty-secrets".
- `trusty-sld-lint`: contributor linter for spec-linked docs. "trusty-sld-lint".
- `trusty-summarizer`: fast file summaries, classes and outlines. "trusty-summarizer".
- `trusty-websearch`: library, web search and page fetch. "Libraries".

## Install and update

- First install: the user runs the installer one-liner from the repository
  README. It installs `trusty-installer` (alias `tctl`) and runs
  `trusty-installer install`, which installs the stable set. The order:
  1. Once trusty-mpm is in place, the installer runs `tm content update`,
     then `tm install`, then `tm fleet init --no-launch`. That creates the
     Architect project and starts no session.
  2. The installer prints the next-steps box, which names `tm architect`.
  3. The user runs `tm architect`, which starts the Architect and attaches.
- The stable set: trusty-search, trusty-memory, trusty-analyze, trusty-review,
  tga, trusty-events, trusty-console, trusty-architect, trusty-summarizer,
  trusty-mpm and trusty-installer. `tctl install` skips trusty-events, which is
  internal.
- One member: `tctl install <member>`; `--dry-run` shows the plan first.
- Updates: `tctl updates` lists them, `tctl upgrade --check` reports,
  `tctl upgrade [<member>...]` applies (alias `tctl update`),
  `tctl self-update` updates the installer.
- Content: `tm content update` fetches the instructional content. The
  installer runs it after it installs or upgrades trusty-mpm.
- Daemons: `tctl up` starts the core stack in order;
  `tctl start|stop|restart <member>` manage one member.
- A crate outside the stable set installs by hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools <crate> --locked`.

## Health sweep

1. `tctl status`: one-line stack verdict.
2. `tctl stack health`: fast liveness sweep of every member.
3. `tctl stack doctor [<member>]`: deep sweep with remediation.
4. `tm doctor`: the harness checks, one row per check.

On a failure, run the failing member's own health verb from its section next.

## trusty-mpm

- For: the harness (binaries `tm` and `trusty-mpm`). It runs Claude Code
  sessions, the tm daemon, the Architect's commands, and the secrets and
  memory front ends.
- Install: the installer (`tctl install trusty-mpm`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-mpm --locked`,
  then `tm content update`.
- Health: `tm doctor` (full diagnostic), `tm health` (daemon reachability),
  `tm status` (daemon and sessions). Daemon: `tm start`, `tm stop`, `tm restart`.
- Configure: map, "trusty-mpm" and "Shared stores".

## trusty-architect

- For: the Architect's scheduler and helper binaries (`trusty-architect-*`).
  `tm architect` and the Architect's launchd agent run them.
- Install: the installer (`tctl install trusty-architect`). The Architect
  project itself: the installer runs `tm fleet init --no-launch`; `tm architect`
  starts its session.
- Health: `tm fleet status` (set up and running), `tm architect drift`
  (managed files against this binary's bundle).
- Configure: map, "trusty-architect": the IL schedule (`tm il config`) and
  the watched projects (`tm fleet project`).

## trusty-installer

- For: install, upgrade, health and lifecycle of the stable set (binaries
  `trusty-installer` and `tctl`).
- Install: the installer one-liner. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-installer --locked`.
- Health: `tctl version`, `tctl doctor`, and the "Health sweep".
- Configure: `tctl config [<member>...]` prints each member's merged
  configuration, read-only, secrets redacted. Map, "trusty-installer".

## trusty-search

- For: machine-wide hybrid code search (BM25, vector and knowledge graph)
  with an MCP server. Its daemon also runs `trusty-embedderd`.
- Install: the installer (`tctl install trusty-search`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-search --locked`.
- Health: `trusty-search health`, `trusty-search doctor`,
  `trusty-search service status`; logs: `trusty-search service logs`.
- Configure: map, "trusty-search": memory limits, indexes, project hints.

## trusty-memory

- For: memory palaces over MCP (stdio and a Unix socket), with a daemon.
- Install: the installer (`tctl install trusty-memory`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-memory --locked`.
- Health: `trusty-memory doctor`, `trusty-memory palace stats`;
  logs: `trusty-memory service logs`.
- Configure: map, "trusty-memory": models, consolidation, palace pins.

## trusty-analyze

- For: a code-analysis sidecar daemon for trusty-search (complexity, smells,
  quality, facts).
- Install: the installer (`tctl install trusty-analyze`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-analyze --locked`.
- Health: `trusty-analyze health` (both daemons), `trusty-analyze status`,
  `trusty-analyze doctor`, `trusty-analyze socket`.
- Configure: map, "trusty-analyze".

## trusty-review

- For: LLM-backed review of GitHub PRs and diffs through AWS Bedrock or
  OpenRouter.
- Install: the installer (`tctl install trusty-review`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-review --locked`.
- Health: `tctl stack doctor trusty-review`; `trusty-review content check`
  confirms the installed content it reads.
- Configure: map, "trusty-review".

## trusty-console

- For: a web console that detects the running trusty services, one card each.
- Install: the installer (`tctl install trusty-console`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-console --locked`.
- Health: `trusty-console service status`, `trusty-console port`;
  logs: `trusty-console service logs`.
- Configure: map, "trusty-console".

## trusty-summarizer

- For: fast, low-inference file summaries, classes and line-range outlines.
- Install: the installer (`tctl install trusty-summarizer`). By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-summarizer --locked`.
- Health: `trusty-summarizer server status` (the warm server).
- Configure: map, "trusty-summarizer".

## trusty-markdown

- For: converting local documents (PDF, DOCX, PPTX, HTML, CSV, JSON, text)
  to Markdown: a library, a CLI (`trusty-markdown <file>`) and an MCP stdio
  server (`trusty-markdown mcp --root <dir>`).
- Install: not in the stable set, and not on crates.io yet. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-markdown --locked`.
  PDF, DOCX, PPTX and HTML also need the converter worker
  `trusty-summarizer-convert`; from a checkout,
  `cargo install --locked --path workers/summarizer-convert`.
- Health: no health verb. Without a usable worker, those four formats fail
  with `worker_missing`.
- Configure: no settings file; `--worker` or `$TRUSTY_SUMMARIZER_CONVERT`
  names the worker, and `mcp --root` sets the directories it may read.

## trusty-events

- For: the event bus daemon: one Unix socket for event ingest and
  subscription, and a day-rotated log.
- Install: not installed by `tctl install`. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-events --locked`,
  then `tctl start trusty-events`.
- Health: the `events` row of `tm doctor`.
- Configure: `trusty-events serve` flags only. Map, "Environment variables".

## trusty-assistants

- For: the assistant core (binary `ta`, alias `tagent`): channels,
  listeners, memory, knowledge and an MCP surface.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-assistants --locked`.
- Health: no health verb. `ta list` lists the instances; `ta --version`.
- Configure: map, "trusty-assistants": the user profile, instances.

## trusty-code

- For: the per-project, Claude-Code-compatible coding harness (binary `tcode`).
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-code --locked`.
- Check `command -v tcode` first. If `tcode` is absent, trusty-code is not
  installed: install it as above, or answer without its commands.
- Health: `tcode session list` (sessions the daemon knows), `tcode paths show`.
- Configure: map, "trusty-code".

## trusty-code-gui

- For: the Tauri desktop shell for `tcode`.
- Install: not in the stable set. Built from source with `cargo tauri build`
  in the crate directory.
- Health: no health verb; it talks to the `tcode` daemon.
- Configure: nothing of its own.

## trusty-secrets

- For: project and owner secret storage, with an OS Keychain backend. `tm`
  starts its `trusty-secrets serve` socket on demand; it exits after 60 s idle.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-secrets --locked`.
- Health: `tm secrets doctor` (socket and backend reachability).
- Configure: map, "trusty-secrets". Every change here is a secret change.

## trusty-browser

- For: a broker and MCP server (`trusty-browser`, `trusty-browser-mcp`) that
  lets agents drive the user's own Chrome profile through paired grants.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-browser --locked`,
  then `trusty-browser install-service`.
- Health: `trusty-browser pairings`, `trusty-browser grants`.
- Configure: map, "trusty-browser and trusty-computer".

## trusty-computer

- For: a broker and MCP server (`trusty-computer`, `trusty-computer-mcp`)
  that lets agents drive one granted macOS app.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-computer --locked`,
  then `trusty-computer install-service`.
- Health: `trusty-computer status`, `trusty-computer grants`.
- Configure: map, "trusty-browser and trusty-computer".

## trusty-gworkspace

- For: the Google Workspace MCP server (binary `trusty-gworkspace-mcp`).
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-gworkspace --locked`,
  then `trusty-gworkspace-mcp setup`.
- Health: `trusty-gworkspace-mcp doctor`, `trusty-gworkspace-mcp accounts list`.
- Configure: map, "trusty-gworkspace".

## trusty-channels

- For: chat channels: a deny-by-default route policy and the `gchat-mcp`,
  `telegram-mcp` and `slack-mcp` servers.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-channels --locked`;
  `slack-mcp` needs `--features unrouted-slack-mcp`.
- Health: `tm channels routes list` prints the routes in effect and every
  finding.
- Configure: map, "trusty-channels".

## trusty-okf

- For: building and importing OKF (Open Knowledge Format) bundles.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-okf --locked`.
- Health: `trusty-okf import status`.
- Configure: map, "trusty-connectors" (import grants).

## trusty-connectors

- For: the `okf-adapter-gmail` and `okf-adapter-gdocs` programs that
  `trusty-okf` import runs.
- Install: not in the stable set. By hand:
  `cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-connectors --locked`.
- Health: no health verb; a failed import names the adapter.
- Configure: map, "trusty-connectors".

## trusty-publish-guard

- For: contributors only. It detects unpublished source drift under a crate
  version already on crates.io (binary `publish-guard`). Users do not need it.

## trusty-sld-lint

- For: contributors only. It lints spec-linked documentation in a repository
  (binary `sld-lint`). Users do not need it.

## Libraries

Nothing to install or configure; the binaries that use them carry them.

- `tc-services`: Granola and Google Workspace service adapters.
- `trusty-agents-common`: the agent-plugin surface for ta, tcode and tm.
- `trusty-code-tui`: the terminal-UI seam of trusty-code's interactive mode.
- `trusty-common`: shared utilities, streaming chat and the credential store.
- `trusty-crate-contracts`: cross-crate contract tests; never published.
- `trusty-daemon-common`: plumbing for the browser and computer brokers.
- `trusty-delegation-guard`: wire types for the tm delegation guard.
- `trusty-embedderd`: the embedding daemon; trusty-search builds its binary.
- `trusty-embedderd-py`: the opt-in Python embedding sidecar for trusty-search.
- `trusty-filer`: the organize primitive; plans, applies and undoes file moves inside the folders a caller grants. Not published yet.
- `trusty-mcp`: shared JSON-RPC and MCP primitives.
- `trusty-progress`: progress display for tctl and tm.
- `trusty-websearch`: web search and page fetch.

## Configuration map

### How you configure

- Use the change command in the row. Edit a file by hand only where the row
  says `none (GAP)`, and say that it is a hand edit.
- Confirm with the user before any change that needs a daemon restart, and
  before any change to a secret or credential. Never print a secret value;
  the read commands print names only.
- Never pass a secret value as a command argument: it lands in shell history
  and the process list. Let the user type it at the hidden prompt
  (`tm config keys set <PROVIDER>` with no VALUE, on a terminal), or pipe it
  through stdin (`tm config keys set <PROVIDER>` reads one line;
  `tm auth set-token` with no `--token` reads stdin; `tm secrets set
  --value -` reads stdin). `tm env set` takes its value from the Keychain
  only. `tm auth set-token` has no hidden prompt, so the user pipes the token
  in.
- `installer default`: the installer or the built-in default sets it, and it
  usually stays. `Architect choice`: it depends on the user, the machine or
  the projects, so you choose it with the user.
- Restart `unknown` means no reload point is known; check the daemon's
  behaviour before you promise a live change.
- `<bin> config keys` works for `tm`, `trusty-search`, `trusty-memory`,
  `trusty-analyze`, `trusty-review`, `trusty-console`, `tcode`, `ta` and
  `tctl`, with the verbs `list`, `set`, `test` and `unset`.

### Shared stores

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Inference provider API keys | `~/.trusty-tools/credentials.toml` (0600) or the OS keyring; environment wins | none | `<bin> config keys list` | `<bin> config keys set` / `unset`; `test` probes | unknown | Architect choice |
| Other credential names (Slack, Telegram, GitHub, Jira, Linear, Brave, Google OAuth) | the same registry; Keychain through trusty-secrets | none | `tm secrets list` | `tm secrets set` / `remove` / `import` / `assign`; `tm env set` for a dotenv file | no | Architect choice |
| Machine `secrets:` section (default_backend, project_vaults, audit, onepassword, keeper, github_actions, vercel, remote_hosts) | `~/.trusty-tools/trusty-common/config.yaml` | Keychain backend, audit on | `tm secrets doctor` (reachability) | none (GAP) | no | Architect choice |
| projects_root, config_dir | `~/.trusty-tools/install.toml` | `~/trusty-mpm-projects`; config_dir unset | `tm paths show` | `tm paths set --projects-root --config-dir` (user terminal only) | no | installer default |
| claude_config_dir, codex_home | `~/.trusty-tools/install.toml` | unset | `tm paths show` | none (GAP) | no | installer default |
| Per-crate config file | `~/.trusty-tools/<crate>/config.yaml` | absent: built-in defaults | per crate | per crate | per crate | installer default |
| Project palace pin | `<project>/.trusty-tools/trusty-memory.yaml` | derived from the project | none | `trusty-memory link` | no | Architect choice |
| Shared MCP server list (read by tcode and ta) | `~/.trusty-tools/mcp/servers.toml` | empty | none | none (GAP) | unknown | Architect choice |

### trusty-mpm

`tm config` below means the `~/.trusty-tools/trusty-mpm/config.yaml` file;
`tm toml` means `~/.trusty-mpm/config.toml`. MCP `config_read` and
`config_write` are tools of the tm MCP server; the console Config tab calls
the same two.

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| workspace_root_template | tm config | `~/trusty-mpm-projects` | MCP `config_read`; `tm paths show` | MCP `config_write`; console Config tab | no | installer default |
| worktrees_dirname | tm config | `.worktrees` | MCP `config_read` | none (GAP) | unknown | installer default |
| auto_resume | tm config; the console toggle file overrides | unset | MCP `config_read` | MCP `config_write`; console toggle; `tm supervisor --auto-resume` | yes, tm daemon | Architect choice |
| default_model | tm config | `sonnet` | MCP `config_read` | MCP `config_write` | no, next launch | Architect choice |
| Per-project github.config_dir, token_env, account, host, commit_name, commit_email, untracked_sync | tm config | unset | MCP `config_read` | MCP `config_write` with project_name | no, next spawn | Architect choice |
| Per-project default_branch, description, stack_hint, gh_user, worktree | project registry | worktree true | `tm projects config <name>` | `tm projects config <name> set` / `unset` | no | Architect choice |
| Per-project repo_url, name, tags, gh_account | project registry | none | `tm projects show` | `tm projects register`; `tm projects config <name> tags` | no | Architect choice |
| watch.repo, label, interval_secs | tm config | none | MCP `config_read` | none (GAP) | no, next `tm watch` | Architect choice |
| Global github.config_dir, token_env, account, host | tm config | host `github.com` | MCP `config_read` | none (GAP) | no | Architect choice |
| daemon.allow_mcp_spawn | tm config | false | MCP `config_read` | none (GAP) | yes, tm daemon | installer default |
| tmux.history_limit, mouse, alternate_screen | tm config | 10000, true, false | MCP `config_read` | none (GAP) | yes: running tmux sessions keep the old values | installer default |
| untracked_sync.enabled, patterns | tm config | enabled; the project dotenv files | MCP `config_read` | MCP `config_write` (per project) | no | installer default |
| log_drain.* (11 keys) | tm config | off; 900 s; 30 d retention | MCP `config_read` | none (GAP) | yes, tm daemon | Architect choice |
| agents.*, ticketing.* (assignee, labels) | tm config | assignee `@me` | MCP `config_read` | none (GAP) | unknown | Architect choice |
| disk.keep_list, max_usage_pct, ledger_reclaim_remove | tm config | empty, 90, false | MCP `config_read` | none (GAP) | unknown | Architect choice |
| startup_context.enabled, ceiling_tokens, sessions | tm config | on, 50000, 10 | `tm doctor` row `startup_context` | none (GAP) | no | installer default |
| build.cargo_target_dir, build_jobs, sccache | tm config | per-repo target dir; half the cores (min 2); false | `tm doctor` row `rust_build_env` | `tm doctor --fix --only rust_build_env` previews the repair; add `--yes` to apply it (seeds absent keys only); otherwise none (GAP) | no | Architect choice |
| channels (Slack and Telegram routing) | tm config | none | none | none (GAP) | yes, bot process | Architect choice |
| agents.sources, skills.sources, manifest.repo, git_ref, ttl_hours | tm toml | catalog defaults | `tm catalog status` | none (GAP) | no, next catalog sync | installer default |
| models.default, agents, tiers | tm toml | built-in tiers; `sonnet` | none | none (GAP) | no, next launch | Architect choice |
| pm.circuit_breaker, pm.prompt_self_improvement | tm toml | unset, false | none | none (GAP) | no, next launch | installer default |
| hooks.prompt_context | tm toml | true | none | none (GAP) | no, next launch | installer default |
| pm_guard.enabled | tm toml | true | `tm doctor` row `pm_guard` | none (GAP); a trust anchor | next session launch | installer default |
| pm_guard.runtime_checkouts, documents_repos | tm toml | empty | none | none (GAP); a trust anchor | no | Architect choice |
| [accounts] org to gh login | tm toml | no table | `tm doctor` row `org_accounts` | none (GAP) | no, next clone | Architect choice |
| session_refs.enabled | tm toml | true | none | none (GAP) | unknown | installer default |
| idle_auto_stop.* (5 keys) | tm toml | disabled | none | none (GAP) | yes, tm daemon | Architect choice |
| catchup.* (5 keys) | tm toml | true, true, true, 50, 15 | none | none (GAP) | no | installer default |
| presence.request_ttl_minutes, rp_id, rp_origin | tm toml | 5, unset, unset | `tm presence devices list` | none (GAP) | unknown | Architect choice |
| session_manager.* (4 groups) | tm toml | disabled | none | none (GAP) | yes, tm daemon | Architect choice |
| control_plane.max_concurrent_sessions, launch_stagger_ms, auth_timeout_secs, observability | tm toml | 5, 2000, 30, off | none | none (GAP) | yes, tm daemon | Architect choice |
| style.active | tm toml | unset | none | none (GAP) | no, next launch | Architect choice |
| Project worktree | `<project>/.trusty-mpm.toml` | true | `tm projects config <name>` | `tm projects config <name> set worktree` | no, next spawn | installer default |
| Project agent_worktree, default_model, prompt_self_improvement | `<project>/.trusty-mpm.toml` | true, `sonnet`, false | none | none (GAP) | no, next spawn | Architect choice |
| Optimizer default level | `~/.trusty-mpm/framework/hooks/optimizer.toml` | `trim` | `tm optimizer status` | `tm optimizer set <level>` | unknown | Architect choice |
| Optimizer per-tool overrides | the same file | none | `tm optimizer status` | none (GAP) | unknown | Architect choice |
| Overseer policy (enabled, deterministic, llm, auto_responses) | `~/.trusty-mpm/framework/hooks/overseer.toml` | disabled | `tm overseer status` | none (GAP) | yes, tm daemon | Architect choice |
| Claude OAuth token for managed sessions | tm token store | none | `tm auth status` | `tm auth set-token` / `clear-token` | no, next spawn | Architect choice |
| gh account per org or project | `[accounts]`, the registry, `--account` | the ambient `gh` login | `tm doctor` | `tm --account <login>`; `tm projects register --gh-account` | no | Architect choice |
| User-scope MCP servers | tm's own Claude config dir | none | `tm mcp list` / `get` | `tm mcp add` / `remove` | no, next session | Architect choice |
| Services manifest | `~/.claude-mpm/services.yaml` | built-in manifest | `tm services list` | `tm services init` writes the defaults; edits none (GAP) | no | installer default |
| Telegram and Slack bots | bot store | unpaired | `tm telegram status` | `tm telegram pair` / `start` / `stop`; `tm slack start` / `stop` | yes, bot process | Architect choice |
| Supervisor interval and classify | per-run flags | 30 s; classify on | none | `tm supervisor --interval --no-classify --auto-resume` | yes, supervisor | installer default |
| Content pin | content store | bundled | `tm content status` | `tm content install` / `update` | no | installer default |

### trusty-architect

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| IL schedule (thresholds, enrolled sessions) | `<architect>/local/il-schedule.json` | built-in preset | `tm il config show` | `tm il config set` / `enroll` / `remove` / `update` / `reset` | no | installer default |
| Watched projects | the Architect registry | none | `tm fleet project list` | `tm fleet project add` / `remove` | no | Architect choice |
| Poller thresholds and paths (14 variables) | environment | built-in values | none | none (GAP) | yes, `tm architect serve` | installer default |

### trusty-search

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| memory-limit (daemon RSS ceiling, MB) | daemon runtime state | 25% of host RAM, clamped to 1024-65536 MB, set at daemon start; `TRUSTY_MEMORY_LIMIT_MB` (or `daemon.env`) overrides it, 0 disables | `trusty-search config get memory-limit` | `trusty-search config set memory-limit <MB or off>` | no, live | Architect choice |
| index-memory-limit (indexing RSS ceiling, MB) | daemon runtime state | 75% of host RAM, clamped to 2048-98304 MB, never below memory-limit, set at daemon start; `TRUSTY_INDEX_MEMORY_LIMIT_MB` (or `daemon.env`) overrides it, 0 falls back to memory-limit | `trusty-search config get index-memory-limit` | `trusty-search config set index-memory-limit <MB or off>` | no, live | Architect choice |
| Index name, excludes, lexical-only, no-KG | `indexes.toml` in the trusty-search data dir | gitignore respected | `trusty-search list`; `trusty-search index-status` | `trusty-search index --name --exclude --lexical-only --no-kg --force`; MCP `create_index`, `add_root` | no, reindex | Architect choice |
| Other index keys (include_paths, extensions, domain_terms, path_filter, size caps, follow_links, profile and more) | the same file | see source | `trusty-search index-status` | none (GAP) | no, reindex | Architect choice |
| Project index hints: exclude, paths, include_docs, description | `<project>/.trusty-search.yaml` | std-v1 exclude profile | `trusty-search index-status` | none (GAP) | no, reindex | Architect choice |
| Allowlist `[[index]]` entries | `~/.config/trusty-search/allowlist.toml` | absent | none | none (GAP) | unknown | Architect choice |
| launchd service | LaunchAgent | installed by the installer | `trusty-search service status` | `trusty-search service install` / `uninstall` | yes | installer default |
| Claude Code and git hooks | `settings.json`, `.git/hooks` | none | `trusty-search doctor` | `trusty-search setup`; `trusty-search hook install` / `uninstall` | no | installer default |

### trusty-memory

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| [openrouter] api_key, model | `~/.trusty-memory/config.toml` | empty | none | none (GAP); the key alone also via `trusty-memory config keys set` | yes, trusty-memory daemon | Architect choice |
| [local_model] enabled, base_url, model | the same file | false; a local Ollama URL | none | none (GAP) | yes | Architect choice |
| [semantic_consolidation] enabled, model | the same file | false (it costs money) | none | none (GAP) | yes | Architect choice |
| [dream] compact, prune_history_after_days, compact_min_bytes, compact_keep_backup | the same file | on; 90 d; 64 MiB; backup kept | `trusty-memory palace stats` | none (GAP); `trusty-memory palace compact` runs once | yes | installer default |
| Palace name, description, rooms, wings | the palace store | per palace | MCP `palace_info`, `room_list`, `wing_list` | MCP `palace_update`, `palace_rename`, `room_create`, `room_rename`, `wing_create`, `wing_rename` | no | Architect choice |
| Palace backup, restore, migrate, delete | the palace store | none | `trusty-memory palace stats` | `trusty-memory palace backup` / `restore` / `migrate`; MCP `palace_delete` | no | Architect choice |
| Daemon service | LaunchAgent | installed by the installer | `trusty-memory doctor` | `trusty-memory service install` / `start` / `stop`; `trusty-memory setup` | yes | installer default |

### trusty-review

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Repository review template | `<repo>/.trusty-review.toml` | built-in template | none | none (GAP) | no, next run | Architect choice |
| Voice package | bundled content | `house` | none | none (GAP) | no | installer default |

### trusty-analyze

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Daemon socket | runtime | a per-user socket | `trusty-analyze socket` | none (GAP; environment only) | yes | installer default |
| Claude Code and editor integrations | `settings.json` and editor files | none | `trusty-analyze doctor` | `trusty-analyze setup` | no | installer default |

### trusty-assistants

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| User profile: name, email, timezone, location | `~/.trusty-agents/user.toml` | not set | `ta config profile show` | `ta config profile set --name --email --timezone --location` | no | Architect choice |
| Provider lock `[providers] lock` | `~/.trusty-agents/config.toml` | none | none | none (GAP) | yes, ta ask daemon | Architect choice |
| Instance definition (agent, llm, system_prompt, tools and 9 more sections) | `~/trusty-agents/<instance>/agent.toml` | model falls back to a built-in default | `ta list` | none (GAP) | yes, ta ask daemon | Architect choice |

### trusty-code

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Project config root (agents, skills, settings.json, mcp.toml) | `<project>/.trusty-code/` | `.trusty-code/` wins over `.claude/` | `tcode paths show` | `tcode paths import` copies older config; edits none (GAP) | yes, `tcode serve` | Architect choice |
| Permissions | `.trusty-code/settings.json` | prompt | none | none (GAP); a per-run mode flag | no | Architect choice |
| Private state | `~/.trusty-code/` (0700) | none | `tcode paths show` | none (GAP) | no | installer default |

### trusty-secrets

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Stored secrets, project and owner scopes | Keychain, or a file, 1Password or Keeper backend | none | `tm secrets list` (names only) | `tm secrets set` / `remove` / `import` / `copy` / `assign` / `migrate` | no | Architect choice |
| Unlock grant | server memory | locked; 8 h at most | `tm secrets doctor` | `tm secrets unlock` / `lock` | no | Architect choice |
| Audit log | `~/.trusty-tools/trusty-secrets/audit/audit.jsonl` | on; rotates at 8 MiB | none | none (GAP); machine `secrets.audit` | no | installer default |
| Socket | `~/.trusty-tools/trusty-secrets/secrets.sock` | that path | `tm secrets doctor` | none (GAP; environment only) | yes, on next start | installer default |

### trusty-console

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| HTTP bind address and port | `trusty-console serve` flags; environment | see source | `trusty-console port` | `trusty-console serve` flags; otherwise none (GAP) | yes | installer default |
| LaunchAgent | plist | installed by the installer | `trusty-console service status` | `trusty-console service install` / `uninstall` | yes | installer default |

### trusty-installer

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Effective member configuration | each member's own files | none | `tctl config [<member>...]` | none; read-only by design | no | installer default |
| Release download token (`GH_TOKEN`) | environment | none | none | none (GAP) | no | Architect choice |

### trusty-gworkspace

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| OAuth tokens and profiles | `~/.gworkspace-mcp/tokens.json` | none | `trusty-gworkspace-mcp accounts list` | `trusty-gworkspace-mcp setup`; `accounts default` / `remove` | no | Architect choice |

### trusty-connectors

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| `[[inbound_grant]]`, `[[gdocs_grant]]` (store, account, review) | `~/.config/trusty-connectors/config.toml` | no file, no grant | none | none (GAP); written by hand after a review | no, read per request | Architect choice |

### trusty-summarizer

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Config sections (concurrency, references, max_file_bytes, outline, find, summary, classifier, cache, convert, warm, backends) | `~/.config/trusty-summarizer/config.toml` or `--config` | every field has a default | none | none (GAP) | yes, warm server | installer default |

### trusty-channels

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Channel routes | `<project>/.trusty-channels/routes.toml`; `channels:` in tm config | none: zero routes | `tm channels routes list` | `tm channels routes add` / `remove` (on a branch; live after the PR merges) | unknown | Architect choice |

### trusty-browser and trusty-computer

| Setting | Where | Default | Read | Change | Restart | Class |
|---|---|---|---|---|---|---|
| Computer grants (bundle, pid, window, ttl, tools) | broker state dir | none | `trusty-computer grants`, `status` | `trusty-computer grant` / `revoke` / `lockout` / `unlock` | no | Architect choice |
| Chrome pairings, grants, native hosts | broker state | none | `trusty-browser pairings`, `grants` | `trusty-browser install-host` / `unpair` / `revoke-grant` / `revoke-grants` / `install-service` | yes, service | Architect choice |
| Signing identity | environment | none | none | none (GAP); `--sign-identity` at install | no | Architect choice |

### Environment variables

Every crate also reads environment variables: overrides and tuning knobs, 582
in all. None has a persisted setter, so each counts as a GAP, and a running
daemon sees a change only after a restart. They are documented in the
environment-variables reference page in the trusty-tools repository docs,
which is not part of this Architect directory.

| Crate | Variables |
|---|---|
| trusty-common (shared by every binary) | 201 |
| trusty-search | 99 |
| trusty-mpm | 71 |
| trusty-review | 65 |
| trusty-memory | 55 |
| trusty-code | 15 |
| trusty-architect | 13 |
| trusty-assistants | 13 |
| trusty-analyze | 10 |
| trusty-summarizer | 9 |
| trusty-secrets | 7 |
| trusty-embedderd | 5 |
| trusty-console | 4 |
| trusty-embedderd-py | 4 |
| trusty-gworkspace | 3 |
| trusty-agents-common | 2 |
| trusty-installer | 2 |
| trusty-browser | 1 |
| trusty-channels | 1 |
| trusty-computer | 1 |
| trusty-progress | 1 |
