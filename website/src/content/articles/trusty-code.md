---
title: "trusty-code: A Coding Harness That Already Knows Your Project"
slug: trusty-code
summary: "trusty-code (tcode) is a per-project coding harness. It reads your existing .claude/ agents, skills and settings, and a PM agent delegates each task to typed sub-agents."
kind: feature
status: draft
author: Bob Matsuoka
---

Every project already carries its own setup: agents, skills, MCP connections, a `CLAUDE.md`, a set of permissions. A coding agent that ignores that setup makes you rebuild it, and one that half-reads it gives different answers than the one you tuned.

trusty-code, with the binary `tcode`, is the coding harness in the trusty-tools family. It runs one orchestration server per project and reads the configuration you already wrote. A PM agent takes the task, follows a research, plan, implement, verify workflow, and hands the work to typed sub-agents. It is released, at version 0.8.2.

## Who It Is For

It is for developers who already work with Claude Code and have agents, skills and settings in `.claude/` that they don't want to throw away. It is also for anyone running trusty-mpm, where trusty-code is the layer that executes per-project coding work while trusty-mpm launches and oversees the sessions.

The README says Claude Code is optional but recommended, and that standalone use is not yet documented. Read it as a harness for people already in that ecosystem.

## What It Does

One `tcode serve` process runs per project. Clients talk to it from the CLI, a terminal UI, or over MCP.

- **Claude Code compatibility.** It looks up agents, skills, plugins, `settings.json` and `CLAUDE.md` in `.trusty-code/` first, then `.claude/`, then the older `.open-mpm/`. It reads the last two and never writes to them. Writes go to `.trusty-code/` only, and a write that tries to escape through a symlink is refused.
- **Typed sub-agents.** The bundled roster includes `pm`, `engineer` and review and QA agents, plus four workflow specialists: `ticketing`, `version-control`, `local-ops` and `documentation`. The ticketing and version-control agents report the issue or pull request URL back so the PM can carry it into the next brief.
- **Per-agent models.** Each agent can name its own model, routed through AWS Bedrock or OpenRouter. The built-in default is `anthropic/claude-sonnet-5` on OpenRouter. The aliases `opus`, `sonnet` and `haiku` work anywhere a slug does.
- **Sessions you can inspect.** The CLI covers sessions, transcripts, workstreams and the TUI, and `tcode paths show` tells you which config root won for each entry.
- **Local transport only.** The daemon speaks JSON-RPC over stdio or a Unix socket, with the socket at mode `0600`. There is no TCP listener.

## The One Task It Does Best

Pointing a task at a project that already has Claude Code configuration, and running it with that configuration intact.

Start with an import preview:

```sh
tcode paths import --dry-run
```

It prints the plan and writes nothing. The plan copies `.claude/agents/`, `.claude/skills/` and `.claude/settings.json` into `.trusty-code/`. It never overwrites a file you wrote, refuses symlinks and executable files, and refuses a `settings.json` that carries a secret-bearing key. The run you apply matches the preview, and the report lists exactly which files were created. Then give the PM a task, and cap the loop and pick models per run:

```sh
tcode run-task pm "add a --verbose flag to the CLI and cover it with a test" \
  --pm-model sonnet --engineer-model sonnet --max-turns 8
```

The PM delegates to the engineer, and the session is yours to attach to, cancel or read back with `tcode attach`, `tcode cancel` and `tcode transcript`.

An imported agent is gated to the tools its frontmatter grants. Claude Code tool names such as `Read`, `Edit`, `Grep` and `Bash` map onto tcode's own tools, and names with no equivalent are dropped rather than failing the import.

## How to Try It

Prebuilt binaries exist for macOS on Apple Silicon and Linux on x86_64. Download the newest `trusty-code-v<version>` archive from GitHub Releases, then:

```sh
tar xzf trusty-code-*.tar.gz
chmod +x tcode
sudo mv tcode /usr/local/bin/
tcode --version
```

Or build from source. This needs Rust 1.94 or later:

```sh
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-code --locked
```

To pin a release, add `--tag trusty-code-vx.y.z`, with your version in place of `x.y.z`. You will also need an inference key. `tcode config keys list` shows what is configured, and `tcode config keys test <provider>` checks a key.

If you use trusty-mpm, the README's own route is the installer, then `tm architect`. The manual commands above are kept for reference.

[CONFIRM: whether the crate is published on crates.io and whether `cargo install trusty-code` is a supported route. The README documents only the GitHub Releases and git routes, so only those are given.]

## Limits

- `tcode run-workflow` is reserved and not implemented yet.
- Provider API keys are stored in a `0600` file, `~/.trusty-tools/credentials.toml`, shared with other trusty binaries. The OS keychain is not used, and a key stored there by another tool is invisible to `tcode`.
- Agent inspection (`agents.describe`) is JSON-RPC only. There is no `tcode agents` command.
- Agents carry a flat tool allowlist. Finer grants for writes, shell, network and credentials are a later slice, and the output claims none.
- An OpenRouter account with the zero-data-retention guardrail rejects models whose routing excludes those endpoints. `tcode` names the model and the fix when that happens.
- The import's secret check reads key names, not values. It is not a replacement for a secret scanner.
- Homebrew is planned and not available.

## What Is Coming

A Homebrew formula is under development. The roadmap lists open trusty-code milestones for Claude Code TUI parity, PM-delegated coding tasks and shared instructions, agents and skills, with no dates given here. Capability grants for agents are planned, not shipped.

## Where to Go Next

- The crate: [trusty-code on GitHub](https://github.com/bobmatnyc/trusty-tools/tree/main/crates/trusty-code)
- The README, with the full command reference: [README](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-code/README.md)
- The harness design: [three-harness architecture](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/architecture/harnesses.md)
- Releases: [GitHub Releases](https://github.com/bobmatnyc/trusty-tools/releases)

If your project's agents and skills already live in `.claude/`, run the import preview first. It costs you nothing and shows exactly what tcode would do with them.
