# trusty-tools

**Website: [trustytools.dev](https://trustytools.dev/)**

Unified Rust workspace consolidating the entire trusty-* AI tooling ecosystem.
It combines code search, memory, analysis, orchestration, review, and
operator interfaces in one Cargo workspace. The live package inventory comes
from `cargo metadata`; the human-readable map is
[docs/reference/crate-map.md](docs/reference/crate-map.md).

## Start here: the Architect is the way in

The Architect is the one fleet session per user. It watches the PM sessions
of the projects you name, relays between them and you, and does not implement.
It also does the configuration that needs judgment, such as which projects to
watch and per-project skills and agents.

Setup takes three steps. You do not configure any crate by hand.

1. **Run the installer.** It sets up the harness (`trusty-mpm` and the
   services it needs) and the Architect's files. It does not start a session.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   When it succeeds, the installer ends with this box:

   ```text
   ===================================================================
   Installation complete and verified (ensure + stack health passed).

   Next step:
     tm architect
   The Architect configures the rest.

   Docs: https://github.com/bobmatnyc/trusty-tools
   ===================================================================
   ```

2. **Run `tm architect`.** This is the command the box names. It starts the
   Architect and attaches to it:

   ```bash
   tm architect
   ```

3. **Ask the Architect to configure the rest.** It knows which crate does
   what, and it changes settings for you on request.

If you are an AI agent, read the [AI agents](#ai-agents) section first.

**If the Architect is not available:**

- **A `trusty-architect-*` binary is missing.** `trusty-architect` is an
  optional installer member: when it fails to install, the other members still
  install. `tm architect sched` names the missing binary and the fix: run
  `tctl install` or `cargo install trusty-architect`.
- **Linux.** The installer supports Linux x86_64 and Linux arm64. `tctl
  install` places no Linux service units. See [Installation](#installation) for the
  prerequisites.

| Crate | What it is | Install (the installer does this for you) |
|---|---|---|
| [trusty-mpm](#trusty-mpm--meta-harness-multi-agent-orchestration) | PM-style multi-agent orchestration over coding work | `tctl install trusty-mpm` |
| [trusty-memory](#trusty-memory--memory-palace-storage-engine) | Long-term memory storage with semantic search and an embedded UI | `tctl install trusty-memory` |
| [trusty-search](#trusty-search--hybrid-code-search) | Machine-wide hybrid code search — BM25 + vector + KG fusion, MCP server | `tctl install trusty-search` |
| [trusty-review](#trusty-review--llm-backed-pr-review) | LLM-backed review of GitHub PRs and diffs via AWS Bedrock or OpenRouter | `tctl install trusty-review` |
| [trusty-analyze](#trusty-analyze--code-analysis-sidecar) | Sidecar code-analysis daemon for trusty-search: complexity, smells, quality, facts | `tctl install trusty-analyze` |

## Flagship Crates

The installer sets up each crate below, and the Architect configures it. Start
with [Start here](#start-here-the-architect-is-the-way-in). The quick starts
below are the advanced, manual alternative for readers who skip the Architect.
AI agents do not use them before the Architect runs.

### trusty-mpm — Meta-Harness Multi-Agent Orchestration

PM-style multi-agent orchestration over coding work: manages multi-project
sessions, relays hooks, and exposes an MCP server to Claude Code sessions,
delegating coding tasks to `trusty-code`.

**What you get:**
- PM-style orchestration of Claude Code sessions, delegating coding tasks to
  specialist agents such as `trusty-code` (`tcode`)
- Multi-project session management with hook relaying
- An MCP server exposed to Claude Code sessions
- A TUI dashboard (`tm tui`) and a Telegram bot (`tm telegram pair`)

**Quick start (manual route):**
```bash
cargo install trusty-mpm --locked
tm start
tm launch   # run from the project directory, or pass it: tm launch <dir>
```

See [crates/trusty-mpm/README.md](crates/trusty-mpm/README.md) for full documentation.

---

### trusty-memory — Memory Palace Storage Engine

Long-term memory storage with semantic search, persistent embedding index, and embedded Svelte UI. Store development context, notes, snippets, and retrieve them via natural language.

**What you get:**
- Pure-Rust HNSW vector index (`hnsw_rs`) persisted in `redb` + fastembed embeddings
- Semantic search over all stored memories
- Collection organization (notes, snippets, code patterns, decisions)
- Svelte UI for browsing and editing
- MCP server for Claude Code integration

**Quick start (manual route):**
```bash
cargo run -p trusty-memory -- serve
# Or via MCP stdio:
# Claude Desktop config (macOS: ~/Library/Application Support/Claude/claude_desktop_config.json):
# "trusty-memory": {
#   "command": "cargo",
#   "args": ["run", "-p", "trusty-memory", "--", "serve"]
# }
```

**MCP tools:** `memory_remember`, `memory_recall`, `memory_recall_deep`, `memory_recall_all`, `memory_note`, `memory_list`, `memory_forget`, `list_prompt_facts`, `remove_prompt_fact`, `get_prompt_context`

See [crates/trusty-memory/README.md](crates/trusty-memory/README.md) for full documentation.

---

### trusty-search — Hybrid Code Search

Machine-wide code search daemon with hybrid BM25 + vector + knowledge-graph fusion, fused via Reciprocal Rank Fusion. One install per machine, unlimited named project indexes.

**What you get:**
- Sub-10ms p50 warm query latency on 100k-chunk indexes
- Intelligent query routing (Definition / Usage / Conceptual / BugDebt intent detection)
- Knowledge graph expansion with caller/callee chains
- Branch-aware search (boost results from your current feature branch)
- Auto-tuned memory tiers (5 tiers from 8 GB to 64+ GB RAM)
- Embedded Svelte 5 admin UI
- OpenRouter-backed chat with auto-injected search context

**Quick start (manual route):**
```bash
cargo install trusty-search
trusty-search start
trusty-search index ~/Projects/myproj --name myproj
trusty-search query "fn authenticate" --indexes myproj
```

**MCP tools:** `search`, `search_lexical`, `search_semantic`, `search_kg`, `search_all`, `search_similar`, `grep`, `typeahead`, `get_call_chain`, `index_file`, `remove_file`, `list_indexes`, `create_index`, `delete_index`, `reindex`, `index_status`, `list_chunks`, `search_health`, `chat`, `console_metrics`, `add_root`

See [crates/trusty-search/README.md](crates/trusty-search/README.md) for full documentation.

---

### trusty-review — LLM-backed PR Review

Fast local PR-review service: LLM-backed code review with search and analysis
context, reviewing GitHub PRs and unified diffs via AWS Bedrock or OpenRouter.

**What you get:**
- Fetches GitHub PR diffs, retrieves code context from trusty-search and
  complexity data from trusty-analyze, then calls an LLM to produce a
  structured review verdict
- Ships as a one-shot CLI (`run` / `compare`), a JSON-RPC 2.0 / MCP stdio
  service (`mcp`), and a per-delivery webhook drain spawned by trusty-console
- Dry-run by default — posting a PR comment requires an explicit `--live` flag
- Per-project config and named review templates

**Quick start (manual route):**
```bash
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-review --locked
trusty-review run owner repo 123
```

**MCP tools:** `review_pr`, `review_diff`, `review_health`

See [crates/trusty-review/README.md](crates/trusty-review/README.md) for full documentation.

---

### trusty-analyze — Code Analysis Sidecar

Static code-analysis sidecar for trusty-search: cyclomatic and cognitive
complexity, code smells, quality grading, git temporal decay, concept clustering,
SCIP protobuf ingest, and a `(subject, predicate, object)` facts store backed by
redb. It reads its chunk corpus from trusty-search over HTTP, serves daemon RPC
over a Unix socket, and exposes MCP over stdio.

**What you get:**
- Cyclomatic + cognitive complexity per chunk / file / index
- Configurable code-smell categories with named thresholds
- A–F quality grade aggregation
- Git blame–driven temporal decay scoring (stale high-complexity code)
- k-means concept clustering (BoW or neural embeddings)
- Facts store: typed knowledge triples with provenance, persisted in redb
- SCIP protobuf ingest for LSP-quality symbol data
- Optional ONNX-backed NER over doc comments (feature-gated: `--features ner`)
- Tree-sitter adapters for Rust, TypeScript, JavaScript, Python, Java, Go, Ruby,
  PHP, C, C++, C#, Kotlin, Swift, Scala
- Unix-socket JSON-RPC + MCP parity (every method has a tool equivalent)

**Quick start (manual route):**
```bash
# 1. trusty-search must be running first — it is a hard runtime dependency
cargo run -p trusty-search -- start

# 2. start the analyze sidecar
cargo run -p trusty-analyze -- serve

# 3. analyze a named index
cargo run -p trusty-analyze -- analyze <index-id> --top-k 20
```

**MCP tools:** `analyzer_health`, `complexity_hotspots`, `find_smells`,
`analyze_quality`, `list_facts`, `upsert_fact`, `delete_fact`, `ingest_scip`,
`cluster_concepts`

See [crates/trusty-analyze/README.md](crates/trusty-analyze/README.md) for full
documentation.

---

## Other Crates

The five flagship crates above have their own README links and quick starts.
This is an orientation map for the rest of the workspace, not a second package
registry. For package names, versions, publishability, and targets, use
`cargo metadata --no-deps --format-version 1`; for direct links from every
package to its manifest, source, and documentation, use the
[crate map](docs/reference/crate-map.md).

### Other Daemons / MCP Servers

| Crate | Description | License |
|---|---|---|
| [`trusty-browser`](python/trusty-browser/README.md) | Python service for web-QA workflows in enrolled Chrome profiles over Unix domain sockets | MIT |
| `trusty-console` | Web console for the local trusty service fleet | MIT |
| `trusty-channels` | Native Slack and Telegram MCP servers | MIT |

### Shared Libraries

| Crate | Description |
|---|---|
| `trusty-common` | Tracing, daemon helpers, OpenRouter chat client, shared utilities |
| `trusty-embedderd` | fastembed wrapper — all-MiniLM-L6-v2 INT8 quantised, 384-dim output |
| `trusty-gworkspace` | Google Workspace client (Calendar, Tasks, Drive) |
| `tc-services` | Service adapters (Granola, GWorkspace) |
| `trusty-mcp` | Shared JSON-RPC 2.0 and MCP protocol primitives |
| `trusty-progress` | Shared terminal progress and status rendering |
| `trusty-code-tui` | Shared interactive terminal UI seam |

### MPM Platform (Multi-agent Platform Manager)

| Crate | Description |
|---|---|
| `trusty-code` | Coding harness (`tcode`) |
| `trusty-code-gui` | Desktop shell for `tcode` |

### Supporting Tools & Agents

| Crate | Description |
|---|---|
| `trusty-filer` | Organizes directory trees: plan, apply with a receipt, undo (library) |
| `trusty-installer` | Install/upgrade orchestrator (bins: `trusty-installer`, `tctl` alias) |
| `trusty-markdown` | Converts local documents to Markdown: library, CLI and MCP stdio server (bin: `trusty-markdown`) |
| `trusty-okf` | OKF knowledge-bundle builder: format, profiles, build, import (bin: `trusty-okf`) |
| `trusty-publish-guard` | Internal release parity checker |
| `trusty-sld-lint` | Spec-linked documentation linter |
| `trusty-embedderd-py` | Optional Python/MPS embedding sidecar launcher |

### Analytics & Orchestration

| Crate | Description |
|---|---|
| `trusty-assistants` | Assistant core (formerly `trusty-agents`): channels, listeners, memory, knowledge, and a stdio MCP dispatch surface (`ta`) |
| `trusty-agents-common` | Shared types and utilities for agent framework |

### Moved to their own repo

`tga` (git analytics, formerly the crates/trusty-git-analytics directory) and
`trusty-audit` (auditor handoff client, bins `trusty-audit` and `taudit`, plus
`trusty-audit-ui`) build, release and publish from
[bobmatnyc/trusty-git-analytics](https://github.com/bobmatnyc/trusty-git-analytics).
`tctl install tga` still installs `tga`; `tctl install` does not take
`trusty-audit` by name.

## In Preview

**Trusty Voice** lets you speak instead of typing. It is an early preview, and
you cannot get it yet. Read
[what it does today and what is planned](https://trustytools.dev/articles/trusty-voice).

## Architecture

```
┌───────────────────────────────────────────────────────────────┐
│ User surfaces: tm · tcode · ta · tctl · GUIs                │
└──────────────────────────────┬────────────────────────────────┘
                               │
┌──────────────────────────────▼────────────────────────────────┐
│ Services: search · memory · analyze · review · console       │
│           channels · gworkspace                              │
└──────────────────────────────┬────────────────────────────────┘
                               │
┌──────────────────────────────▼────────────────────────────────┐
│ Shared foundations: common · mcp · embedderd · progress      │
│                     tc-services · kb                         │
└───────────────────────────────────────────────────────────────┘
```

This is a role view, not a dependency graph. Cargo manifests are authoritative
for compile-time edges; runtime edges are documented in the
[crate map](docs/reference/crate-map.md) and the relevant crate README.

## Getting Started

**New to trusty-tools?**

- **Engineers:** Start with [**Install and Run trusty-mpm (tm) on Your Laptop**](docs/getting-started/install-and-run-tm.md) for the quickest path to a working session.
- **Migrating from claude-mpm:** Read [**claude-mpm vs trusty-mpm — Differences & Install**](docs/getting-started/claude-mpm-vs-trusty-mpm.md) to understand what changed and how to migrate.
- **Developers:** Consult [**Build & Test Commands**](#build--test-commands) below.

---

## Installation

### AI agents

Do not configure crates by hand. Run the installer, then hand the session to
the Architect:

1. Run `curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh -s -- -y`.
   The `-y` flag skips prompts. Without `-y`, the script needs a terminal.
2. Run `tm architect` to start the Architect and attach to it.
3. Ask the Architect to configure the rest. Do not edit crate settings or
   write crate configuration files yourself.

See [AGENTS.md](AGENTS.md) for the full agent instructions.

### One-liner: `curl | sh` Bootstrap Installer

Install the platform with one command. The script itself needs no Rust
toolchain: it downloads the prebuilt `trusty-installer` binary. The install
that binary then runs needs `cargo` (and `uv` for `trusty-mpm`); see
Prerequisites below.

```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
```

This downloads the prebuilt `trusty-installer` binary (SHA-256 verified), installs it to `~/.cargo/bin` (or `$CARGO_HOME/bin`), and runs `trusty-installer install` to set up the rest of the platform. That is the managed set listed in the next section, which includes `trusty-mpm` and the Architect's binaries. The `tctl` transitional alias is also installed, so existing muscle-memory commands (`tctl install`, `tctl status`, etc.) continue to work.

**Non-interactive** (CI / scripted):
```bash
curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh -s -- -y
```

**Options** (environment variables):

| Variable | Effect |
|---|---|
| `TRUSTY_VERSION` | Pin a specific version (e.g. `0.2.0`) |
| `TRUSTY_INSTALL_DIR` | Override the install directory (default `~/.cargo/bin`) |
| `TRUSTY_YES=1` | Skip all prompts (same as `-y`) |
| `TRUSTY_FORCE=1` | Re-download even if already installed (same as `--force`) |
| `TRUSTY_NO_MODIFY_PATH=1` | Don't modify your shell PATH |

**Install directory:** every binary goes to `~/.cargo/bin` (`$CARGO_HOME/bin` if set), whether it came from a prebuilt release or from `cargo install`. The script offers to add that directory to your `PATH`; `TRUSTY_NO_MODIFY_PATH=1` turns the offer off, and you then add it yourself: `export PATH="$HOME/.cargo/bin:$PATH"`.

**Prerequisites:**

- `claude` (Claude Code), `git` and `tmux`. The installer checks these and prints a hint for each one it cannot find.
- `rtk`, which `tm compress` uses (without it `tm` falls back to a slower native compressor). On macOS, `brew install rtk`. On Linux the installer prints no remedy; see https://github.com/rtk-ai/rtk. Do not run `rtk init`.
- `cargo` and, for `trusty-mpm`, `uv` on `PATH`: `tctl install --help` states that the install requires them. The installer downloads prebuilt binaries first and runs `cargo install` when no prebuilt exists. A source build with `cargo install` needs the Rust toolchain.

**Network:** the install needs network access. It downloads prebuilt binaries from GitHub Releases and falls back to `cargo install`. When a build is already installed and the crates.io version lookup fails, the installer refuses to replace it and changes nothing.

**Content step:** a fresh install runs `tm content update`, which reaches GitHub. Until it has run, the `content` checks in `tm doctor` fail. Offline, fetch the bundle on a machine with access and install it by hand:

```bash
gh release download <content-vX.Y.Z tag> --repo bobmatnyc/trusty-tools
tm content install --from <dir>/<content-vX.Y.Z tag>.tar.gz
```

The release's `.sha256` sidecar must sit beside the bundle, so download both assets into `<dir>`.

`tctl install` places no Linux service units.

**Supported platforms:** macOS (Apple Silicon), Linux x86_64, and Linux arm64 (`aarch64-unknown-linux-gnu`). macOS Intel is not supported — build from source with `cargo install trusty-installer`.

**Security:** The installer is served over HTTPS and every downloaded binary is SHA-256 verified against its published checksum. The installer script itself is not signed — review it before running if you require higher assurance: https://github.com/bobmatnyc/trusty-tools/blob/main/install.sh

---

### With `tctl` (the control plane)

`tctl` — the `trusty-installer` binary the bootstrap script above puts on your
PATH — is the recommended route for its managed application set:
`trusty-search`, `trusty-memory`, `trusty-analyze`, `trusty-review`,
`trusty-console`, `trusty-architect`, `trusty-summarizer`, `trusty-mpm`, and
`tga`. It installs them, upgrades them
together, knows which run as daemons, and can update its own control-plane
binary. The live set is defined in
[`stable_set.rs`](crates/trusty-installer/src/commands/stable_set.rs).
`tga` comes from
[bobmatnyc/trusty-git-analytics](https://github.com/bobmatnyc/trusty-git-analytics)
releases, with `cargo install` from crates.io as the fallback.

```bash
tctl install                       # the full managed set
tctl install trusty-search         # one member
tctl install trusty-search --dry-run
tctl status                        # what is installed, and which daemons are up
tctl doctor --self-check trusty-search   # DOC-1 conformance check of one member
```

`tctl install` takes `--dry-run` (preview, installs nothing), `--no-service` (binaries only, no service bootstrap; also `TCTL_NO_SERVICE_BOOTSTRAP`) and `--no-verify` (skip the post-install `ensure` and `stack health` pass). `tctl install --help` is authoritative.

`trusty-architect` and `trusty-summarizer` are optional members: a host with no
prebuilt binary for them still gets the rest of the stack. The installer
installs the Architect's binaries, then sets up its project files
(`tm install` and `tm fleet init --no-launch`) without starting a session.

Homebrew below is the alternative when you want one binary and nothing else.

### With Homebrew

Installs individual trusty-* binaries via package manager. Homebrew refuses to
load a formula from a third-party tap until you trust it, so add the tap, trust
the formula, then install it:

```bash
brew tap bobmatnyc/trusty
brew trust --formula bobmatnyc/trusty/trusty-mpm
brew install trusty-mpm
```

For another published binary, use its name in place of `trusty-mpm` in both of
the last two commands: `trusty-analyze`, `trusty-audit`, `trusty-code`,
`trusty-console`, `trusty-git-analytics`, `trusty-installer`, `trusty-memory`,
`trusty-review` or `trusty-search`.

`trusty-audit` and `trusty-git-analytics` are built in
[bobmatnyc/trusty-git-analytics](https://github.com/bobmatnyc/trusty-git-analytics),
not in this repo.

Or combine into a single command. An install by full name trusts the formulae it
names ([Homebrew Tap Trust](https://docs.brew.sh/Tap-Trust)), so this form has no
separate trust step:

```bash
brew install bobmatnyc/trusty/trusty-search \
             bobmatnyc/trusty/trusty-memory \
             bobmatnyc/trusty/trusty-analyze \
             bobmatnyc/trusty/trusty-review \
             bobmatnyc/trusty/trusty-mpm \
             bobmatnyc/trusty/trusty-git-analytics
```

### From Source with Cargo

If you prefer to build from the latest source or need a crate not distributed via Homebrew:

```bash
git clone https://github.com/bobmatnyc/trusty-tools
cd trusty-tools

# Build all crates
cargo build --release

# Run all tests
cargo test

# Install the CLI tools
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-search --locked
# More tools available via: cargo install --git https://github.com/bobmatnyc/trusty-tools <crate> --locked
```

## Build & Test Commands

```bash
cargo build                                          # all crates, debug
cargo check -p <crate-name>                          # fastest crate-scoped check
cargo test -p <crate-name> --no-fail-fast           # every target in one crate
cargo clippy -p <crate-name> --all-targets -- -D warnings
cargo fmt --check
```

See [CLAUDE.md](CLAUDE.md) for feature-gated crates and the risk-based test
ladder. A bare workspace test is a hardening gate, not the normal inner loop.

## Workspace Info

**Single source of truth:** Every crate is co-located under `crates/` with one workspace root and one `Cargo.lock`, so a change spanning several of them is one commit.

**MSRV:** Rust 1.94+ (required by the `aws-config` / `aws-sdk-bedrockruntime` dependencies)

**License:** the workspace package default is MIT. Each package manifest remains
authoritative, including nested private UI packages that may not inherit the
workspace field.

**Where to start:**
- **I want to search code:** Read [crates/trusty-search/README.md](crates/trusty-search/README.md)
- **I want persistent memory:** Read [crates/trusty-memory/README.md](crates/trusty-memory/README.md)
- **I want multi-session orchestration:** Read [crates/trusty-mpm/README.md](crates/trusty-mpm/README.md)
- **I want the assistant core:** Read [crates/trusty-assistants/README.md](crates/trusty-assistants/README.md)
