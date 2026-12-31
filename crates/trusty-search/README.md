# trusty-search

`trusty-search` is a machine-wide hybrid code search service (BM25, vector and knowledge graph) with an MCP server.

Set it up and configure it through the Architect: run the installer, then `tm architect`. The commands below are the manual route, kept for reference.

[![CI](https://github.com/bobmatnyc/trusty-tools/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/bobmatnyc/trusty-tools/actions/workflows/ci.yml)
[![crates.io](https://img.shields.io/crates/v/trusty-search.svg)](https://crates.io/crates/trusty-search)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](./LICENSE)

Machine-wide, blazingly fast hybrid code search service. One install per machine,
one always-on daemon, unlimited named indexes.

## 📚 Documentation

Full documentation lives at the workspace top level in
[`docs/trusty-search/`](../../docs/trusty-search/): the
[research](../../docs/trusty-search/research/) and
[regression-testing](../../docs/trusty-search/regression-testing/) indexes,
engineering [sessions](../../docs/trusty-search/sessions/), and the
[example multi-index config](../../docs/trusty-search/examples/trusty-search.yaml).
This README and the rustdoc stay in-crate; everything else lives under `docs/`.

## System requirements

- **Rust 1.94+** (for source builds)
- **16 GB RAM minimum (default)** — hard-checked at daemon startup. The daemon exits with an actionable error message on under-spec hosts. Set `TRUSTY_SKIP_RAM_CHECK=1` in the daemon environment to bypass this check for small workloads where peak RAM is known to stay well under the memory limit. Bypass at your own risk on large corpora — the default exists because realistic indexing OOMs without it.
- **macOS 12+ or Linux** (Windows: not yet supported)
- **~2 GB disk** for model cache (downloaded on first run to `~/Library/Caches/trusty-search/` on macOS or `$XDG_DATA_HOME/trusty-search/` on Linux)

## Installation

### From GitHub Releases (recommended for binary users)

Prebuilt binaries are available for macOS (Apple Silicon) and Linux (x86_64).

1. Open [GitHub Releases](https://github.com/bobmatnyc/trusty-tools/releases),
   choose the newest `trusty-search-v<version>` release, and download the
   archive for your platform.

2. Extract and install:
   ```bash
   tar xzf trusty-search-*.tar.gz
   chmod +x trusty-search
   sudo mv trusty-search /usr/local/bin/    # or ~/.local/bin/ if you prefer user install
   ```

3. Verify the installation:
   ```bash
   trusty-search --version
   ```

### From Source with Cargo

Requires Rust 1.94 or later ([install Rust](https://rustup.rs/)).

```bash
cargo install --git https://github.com/bobmatnyc/trusty-tools trusty-search --locked
```

This builds from the latest commit on `main` and installs `trusty-search`, `trusty-embedderd` and `trusty-embedderd-py` to `~/.cargo/bin/`. Make sure `~/.cargo/bin/` is on your PATH. If you earlier ran `cargo install trusty-embedderd-py`, run `cargo uninstall trusty-embedderd-py` first.

To install a specific release, replace `<version>` with its tag version:
```bash
cargo install --git https://github.com/bobmatnyc/trusty-tools --tag trusty-search-vx.y.z trusty-search --locked
```

### With Homebrew (recommended)

Homebrew refuses to load a formula from a third-party tap until you trust it.

```bash
brew tap bobmatnyc/trusty
brew trust --formula bobmatnyc/trusty/trusty-search
brew install trusty-search
```

Or install directly without tapping:

```bash
brew install bobmatnyc/trusty/trusty-search
```

Homebrew provides:
- Automatic updates via `brew upgrade trusty-search`
- Standard macOS / Linux PATH integration
- Easy dependency management

### Prerequisites & Special Cases

#### System Requirements

- **RAM**: 16 GB minimum. The daemon performs a hard check at startup and will exit with an actionable error on under-spec hosts. Set `TRUSTY_SKIP_RAM_CHECK=1` to bypass (use at your own risk).
- **Disk**: ~2 GB for the model cache (downloaded on first run to `~/Library/Caches/trusty-search/` on macOS or `$XDG_DATA_HOME/trusty-search/` on Linux).
- **OS**: macOS 12+ or Linux. Windows support is not yet available.

#### Optional: GPU Acceleration

- **macOS with Apple Silicon (M1/M2/M3/M4)**: CoreML GPU acceleration is enabled automatically. No configuration needed. The startup log will confirm: `provider=CoreML (Metal GPU / ANE)`.

#### AL2023 / glibc < 2.38 hosts

`cargo install trusty-search` (no flags) defaults to the `bundled-ort`
feature, which statically links an ONNX Runtime build that requires
**glibc >= 2.38**. **Amazon Linux 2023 ships glibc 2.34** — plain `cargo
install trusty-search` on AL2023 (or any other glibc < 2.38 host) will fail
to start the embedding daemon. Two working options, in order of preference:

1. **Use the prebuilt AL2023 GitHub Release tarball for your architecture** —
   it ships the `load-dynamic` build already configured, no flags needed.
   Both `x86_64-linux-al2023` (Intel/AMD) and `aarch64-linux-al2023`
   (Graviton) are published:
   ```bash
   # ARCH=x86_64 on Intel/AMD, aarch64 on Graviton
   ARCH="$(uname -m)"
   curl -LO https://github.com/bobmatnyc/trusty-tools/releases/download/trusty-search-v<version>/trusty-search-<version>-${ARCH}-linux-al2023.tar.gz
   tar xzf trusty-search-*-${ARCH}-linux-al2023.tar.gz
   ```
   Do **not** substitute the `aarch64-unknown-linux-gnu` asset on AL2023
   arm64: it is built on Ubuntu 24.04 and carries a glibc 2.39 floor, so it
   fails to load on AL2023's glibc 2.34.
2. **Build from source / crates.io with `load-dynamic`**, then point
   `ORT_DYLIB_PATH` at a host-compatible `libonnxruntime.so` from the ONNX
   Runtime **1.24.x** line (e.g. the official ORT 1.24.2 `linux-x64`
   release — or `linux-aarch64` on Graviton — whose library needs only
   glibc 2.27, so it runs on AL2023's glibc 2.34). The `ort` crate this
   build uses (2.0.0-rc.12, `api-24`) refuses any older runtime with
   `expected version >= '1.24.x'`:
   ```bash
   cargo install trusty-search --no-default-features --features load-dynamic --locked
   curl -fsSL https://github.com/microsoft/onnxruntime/releases/download/v1.24.2/onnxruntime-linux-x64-1.24.2.tgz | tar xz -C /opt
   export ORT_DYLIB_PATH=/opt/onnxruntime-linux-x64-1.24.2/lib/libonnxruntime.so.1.24.2
   ```

Both ONNX Runtime binaries this crate installs (`trusty-search` and the
bundled `trusty-embedderd` sidecar) honour the same feature selection — you
do not need to configure them separately. The third binary, the
`trusty-embedderd-py` Python/MPS sidecar launcher, links no ONNX
Runtime; install nothing else to get it. If you install the default `bundled-ort`
build on a glibc < 2.38 host anyway, the daemon now fails fast at startup
with an explicit glibc-version error (instead of hanging for up to
`TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS`, default 180 s) naming both remediations
above.

#### Note: UI-Embedded Build

This crate embeds a Svelte admin UI compiled into the binary. The UI is pre-built and included in releases; no additional steps are needed to use the daemon. The `SKIP_UI_BUILD=1` environment variable only applies to CI/development workflows and should not be set by end users.

### Verify Installation

All installations can be verified by running:

```bash
trusty-search --version
```

Expected output: the semantic version of the installed binary (e.g., `trusty-search 0.24.1`).

## Quick start

The following five steps take you from zero to a running search in under five minutes.

**Step 1 — Start the daemon**

```bash
trusty-search start
```

Expected output:
```
trusty-search daemon starting on http://127.0.0.1:<port>
embedder initialized: model=AllMiniLML6V2(Q) dim=384 provider=CoreML (Metal GPU / ANE)
daemon ready
```

The daemon auto-selects a free port and writes it to `~/Library/Application Support/trusty-search/port.lock`.

**Step 2 — Index a project**

```bash
trusty-search index ~/Projects/myproj --name myproj
```

Expected output:
```
Registered index "myproj" at /Users/me/Projects/myproj
⟳ Indexing myproj [████████░░] 1204/1520 files — 12s remaining
✓ Indexed 14 823 chunks in 142s
```

Re-running is safe — unchanged files are skipped via content fingerprints. Use `--force` to rebuild from scratch.

**Step 3 — Run a search**

```bash
trusty-search query "fn authenticate" --index myproj
```

Expected output:
```
1. src/auth.rs:42 — authenticate (hybrid+kg, score=0.018)
   fn authenticate(ctx: &Context) -> Result<Token> {
2. src/middleware.rs:17 — verify_token (hybrid, score=0.011)
   ...
```

Add `--json` for machine-readable output.

**Step 4 — Open the admin UI**

```bash
trusty-search ui
```

Opens `http://127.0.0.1:<port>/ui` in your browser. The UI provides search, index management, and an OpenRouter-backed chat panel (requires `OPENROUTER_API_KEY`).

**Step 5 — Check status at any time**

```bash
trusty-search status   # daemon version, port, per-index chunk counts
trusty-search doctor   # 6-check diagnostic; add --fix to auto-repair
```

## Using with Claude Code

Add trusty-search as an MCP server with `claude mcp add`, or in the Claude Desktop config (macOS: `~/Library/Application Support/Claude/claude_desktop_config.json`):

### stdio (recommended)

```json
{
  "mcpServers": {
    "trusty-search": {
      "command": "trusty-search",
      "args": ["serve"]
    }
  }
}
```

### No HTTP/SSE transport

`serve` speaks MCP over stdio only. `--with-http`, `--http` and
`--port` are retired: each exits 1 and binds nothing. MCP clients that
need HTTP have no trusty-search endpoint: trusty-console has no MCP route, only a REST proxy
at `/api/{service}/{*path}`. Use stdio (`trusty-search serve`) or the daemon's Unix
socket (`<TRUSTY_DATA_DIR>/trusty-search.sock`, or `TRUSTY_SEARCH_SOCKET`).

Once connected, Claude Code can call `search`, `index_file`, `list_indexes`, and the rest of the surface directly — see [MCP tools](#mcp-tools) for the generated roster. The daemon must be running independently (`trusty-search start`) before Claude Code connects.

## Features

- **Machine-wide daemon** — single install (`cargo install trusty-search`),
  one process, unlimited registered indexes via `DashMap<IndexId, IndexHandle>`
- **Hybrid search** — BM25 (lexical, zero-dep port with camelCase / snake_case
  splitting) + HNSW vector (usearch 2.25, all-MiniLM-L6-v2 INT8) + Knowledge
  Graph 1–2 hop expansion, fused via Reciprocal Rank Fusion (k = 60, always-on)
- **Query intent routing** — sub-ms regex classifier routes every query to one
  of 5 intents and adjusts α / β weights and KG gating per query
- **Branch-aware search** — pass `branch_files` (or just `branch: "feature/foo"`) to
  `POST /indexes/:id/search`; chunks from your branch get a configurable score boost
  (default 1.5×) and every result carries `on_branch: bool`
- **KG symbol graph** — petgraph-backed `SymbolGraph` derived from tree-sitter
  parses, with `EdgeKind` (CALLS / IMPORTS / INHERITS / CONTAINS) score
  multipliers; KG expansion is intent-gated (Usage only)
- **Auto-tuned memory tiers** — 5 tiers (Tiny / Small / Medium / Large / XLarge)
  from < 8 GB up to 64+ GB; chunk caps, batch sizes, cache sizes, and BM25 /
  KG limits computed at daemon startup from detected RAM
- **macOS CoreML auto-detection** — on Apple Silicon the ONNX session
  registers the CoreML execution provider automatically (no `--features`
  flag needed since v0.3.13)
- **Multi-index repo support** — drop a `trusty-search.yaml` at the repo root
  to define per-directory named indexes; `trusty-search index` reads it
  automatically (see [`docs/trusty-search/examples/trusty-search.yaml`](../../docs/trusty-search/examples/trusty-search.yaml))
- **Incremental reindex** — sha2 content fingerprints skip unchanged files
  across daemon restarts; `--force` triggers a full rebuild
- **Zero cold-start queries** — HNSW kept hot (`Duration::MAX` cool-after),
  LRU embedding cache (256+ entries) skips re-embedding on repeat queries
- **Native multi-request** — `Arc<SearchAppState>`, reader-priority `RwLock`,
  one task per socket connection — many concurrent searches against the same
  index never block
- **MCP server** — stdio transport, drop-in for Claude Code ([tool roster](#mcp-tools))
- **Search dashboard** — Collections, Search, Chat and Admin panels, served by
  trusty-console at `/tools/search/`
- **Migration path** — `trusty-search convert` reads `mcp-vector-search`
  configs and re-registers each project as a named index

> **Code quality analysis:** Complexity hotspots, smell detection, and quality grades
> have moved to [trusty-analyze](../trusty-analyze).
> The `complexity_hotspots`, `smells`, and `quality` HTTP endpoints are not served
> from this binary as of v0.2.0.

## Stage 1 IS a daemonized ripgrep

A `lexical_only` index skips embedding entirely. You get BM25 ranking plus
grep-speed pattern matching via a persistent HTTP daemon — no ONNX, no GPU,
no model download.

**Certified performance on a 1,155-file Rust workspace (trusty-tools, May 2026):**

| Metric | Value |
|--------|-------|
| Reindex time | 5.3 s (5,289 ms) |
| Throughput | 4,445 chunks/sec |
| Peak daemon RSS | 698 MB |
| `/grep` P50 latency | 8 ms (vs ripgrep 9 ms — parity) |

Full measurement details: [`docs/trusty-search/regression-testing/v0.14.0-stage1-cert-2026-05-27.md`](../../docs/trusty-search/regression-testing/v0.14.0-stage1-cert-2026-05-27.md)

**When to use lexical-only**: when you want a daemonized BM25 + ripgrep with
HTTP/MCP integration but do not need semantic similarity queries. Reindex is
63× faster than a full hybrid reindex (no embedding), and the daemon fits
comfortably in 700 MB.

**How to enable** — pass `lexical_only: true` in the index create payload:

```bash
curl -s -X POST http://127.0.0.1:7878/indexes \
    -H 'Content-Type: application/json' \
    -d '{"id":"myproject","root_path":"/path/to/project","lexical_only":true}'
```

Or use the `--lexical-only` flag with the CLI:

```bash
trusty-search index /path/to/project --name myproject --lexical-only
```

### Skip-KG mode (`--no-kg`)

A `skip_kg` index runs Stages 1 and 2 (BM25 + vector embed) normally but
permanently skips the Phase 3 Knowledge Graph rebuild (tree-sitter symbol
extraction + petgraph construction). Useful for large documentation-heavy or
generated-code sub-indexes in polyrepos where call-chain navigation is never
needed.

**Savings per index:** ~50–100 MB heap (symbol graph not allocated), ~400 ms
per reindex (tree-sitter extraction pass skipped).

**503 contract:** `GET /indexes/:id/call_chain` returns a structured 503 error
when `skip_kg=true`:
```json
{ "error": "kg_unavailable", "reason": "skipped_by_config", "index": "myproject" }
```
Callers must handle 503 and not assume 404 (index absent).

**Three ways to enable:**

CLI (`--no-kg` — orthogonal to `--lexical-only`):
```bash
trusty-search index /path/to/project --name myproject --no-kg
```

YAML (`trusty-search.yaml`):
```yaml
version: 1
indexes:
  - name: docs
    paths: [docs/]
    skip_kg: true
```

HTTP API:
```bash
curl -s -X POST http://127.0.0.1:7878/indexes \
    -H 'Content-Type: application/json' \
    -d '{"id":"myproject","root_path":"/path/to/project","skip_kg":true}'
```

Machine-wide default (`TRUSTY_NO_KG=1` env var applies to every new index):
```bash
export TRUSTY_NO_KG=1
trusty-search index /path/to/project --name myproject
```

`skip_kg` and `lexical_only` are orthogonal (D1) — setting both suppresses
both the embedder (Stage 2) and the KG rebuild (Stage 3), leaving only BM25.

## File size caps

The indexer skips a file larger than its size cap and lists it in the index
status `skipped_files` with reason `exceeds_size_limit`. Two caps can be set
per index:

| Field | Applies to | Default | Hard ceiling |
|---|---|---|---|
| `source_file_max_bytes` | source and text files | 1 MiB (1048576) | 256 MiB (268435456) |
| `office_file_max_bytes` | pdf, docx, pptx, xls, xlsx, xlsm | 10 MiB (10485760) | 256 MiB (268435456) |

Each accepts 1 byte up to the ceiling. Office extraction and chunking read
the whole file into memory, so the ceiling bounds memory per file. A value of
0 or above the ceiling fails config loading. `data_file_max_bytes`
(64 KiB) still applies on top for json, xml, txt and log files.

Set them in `.trusty-search.yaml` (single index) or per index in
`trusty-search.yaml`:

```yaml
source_file_max_bytes: 2097152    # 2 MiB
office_file_max_bytes: 52428800   # 50 MiB
```

The caps are set when the index is registered (`search.index.create` and the
MCP `create_index` tool, which take the same two fields). An index registered before the caps were set keeps
its old caps: re-registering it answers `size_caps_applied: false` with the
registered and requested caps, and `trusty-search index` prints a warning. To
change the caps, delete the index and run `trusty-search index` again.

## Memory tiers (auto-tuned at startup)

`MEMORY_LIMIT_MB` is computed dynamically as **25% of detected system RAM, clamped to 1–64 GB**. It is not a fixed tier value. The env var `TRUSTY_MEMORY_LIMIT_MB` overrides it. All other limits below are tier-based.

| Tier   | Total RAM  | `MEMORY_LIMIT_MB`     | `MAX_CHUNKS` | `EMBEDDING_CACHE` | `MAX_BATCH_SIZE` | `BM25_CORPUS_CAP` | `MAX_KG_NODES` |
|--------|------------|-----------------------|--------------|-------------------|------------------|-------------------|----------------|
| Tiny   | < 8 GB     | 25% of RAM (≥ 1 GB)   | 50 000       | 500               | 64               | 20 000            | 30 000         |
| Small  | 8–15 GB    | 25% of RAM            | 100 000      | 1 000             | 128              | 50 000            | 75 000         |
| Medium | 16–31 GB   | 25% of RAM            | 200 000      | 5 000             | 256              | 100 000           | 150 000        |
| Large  | 32–63 GB   | 25% of RAM            | 400 000      | 10 000            | 512              | 400 000           | 300 000        |
| XLarge | ≥ 64 GB    | 25% of RAM (≤ 64 GB)  | 800 000      | 20 000            | 512              | 400 000           | 500 000        |

Env vars (`TRUSTY_MAX_CHUNKS`, `TRUSTY_EMBEDDING_CACHE`, `TRUSTY_MAX_BATCH_SIZE`,
`TRUSTY_BM25_CORPUS_CAP`, `TRUSTY_MAX_KG_NODES`, `TRUSTY_MEMORY_LIMIT_MB`,
`TRUSTY_COREML_BATCH_SIZE`, `TRUSTY_COREML_TRIPWIRE_MB`)
always override the tier default. Precedence: shell env > `daemon.env` >
tier default. The resolved tier and all limits are logged at daemon startup.

### Apple Silicon CoreML batch sizing

On Apple Silicon (M1–M4), the ONNX Runtime CoreML execution provider batches
are optimised separately from CPU and GPU tiers:

- **`DEFAULT_COREML_BATCH_SIZE = 32`** — optimal for Apple Neural Engine (ANE).
  Benchmark results on a 19k-chunk corpus show that larger batches (64, 128)
  consume 7–10% more time and 1.2–9.7 GB additional peak RSS with zero
  throughput gain. The ANE has a fixed dispatch budget; batch size scales
  unified-memory allocation but not per-call throughput.
- **`TRUSTY_COREML_TRIPWIRE_MB = 4096`** — safety net for RSS spikes. If a single
  CoreML embedding batch increases RSS by >4 GB, the batch size is automatically
  halved (floor: 1) and a warning is logged. Fires once per reindex.
  Override with `TRUSTY_COREML_TRIPWIRE_MB` env var if your host has different
  memory pressure characteristics.
- Non-fatal RSS probes: failure to read `/proc/self/status` returns 0, disabling
  the tripwire gracefully rather than crashing.

## Query intent → routing weights

| Intent     | α (vector) | β (BM25) | KG-first |
|------------|------------|----------|----------|
| Definition | 0.3        | 0.7      | false    |
| Usage      | 0.5        | 0.5      | **true** |
| Conceptual | 0.7        | 0.3      | false    |
| BugDebt    | 0.1        | 0.9      | false    |
| Keyword    | 0.6        | 0.4      | false    |
| Unknown    | 0.6        | 0.4      | false    |

The classifier is a sub-ms regex over the query text. KG expansion is gated
to `Usage` intent only — caller/callee chains are scored at 70% of the
trigger chunk's RRF score.

### Dated test reports count half

For a conceptual query, at the default mode or `mode: "all"`, a dated test
report takes a 0.5 score factor before the page is cut. A file is a test report
when a folder on its path (below the index root) is in `test_report_dirs`, its
file name holds a `YYYY-MM-DD` date, and its extension is `.md`, `.mdx`,
`.rst`, `.adoc` or `.txt`. `mode: "text"` and semantic search do not apply it.
A named `mode: "code"` takes the rule too for now, because it still runs as
`all` for conceptual queries (#14332).

```toml
# ~/.trusty-search/config.toml — read at daemon start, applies to every index
[search]
test_report_dirs = ["regression-testing", "test-reports", "test-results"]  # default
# test_report_dirs = []                                                    # off
```

Your list replaces the default. Names match whole folder names, ignoring case
and treating `_` as `-`. An invalid entry (empty, `.`, `..`, or one with `/`,
`\` or `*`) stops the daemon from starting.

## Opt-in index allowlist (default-deny)

**trusty-search indexes nothing by default.** Before a path can be registered
(via `POST /indexes`, `trusty-search index`, `PATCH /indexes/:id`, a reindex
`root_path` override, or any MCP tool), it must be APPROVED. Four things
approve a root:

| Approved because | How it gets that way |
|---|---|
| It is listed in `allowlist.toml` | `trusty-search index add <path>`, or edit the file |
| It is a registered project | `tm` writes `~/.trusty-mpm/project-paths.json` |
| It is a provisioned worktree | `<approved>/.claude/worktrees/<id>` or `<approved>/.worktrees/<id>` |
| It sits inside an approved root | e.g. a `trusty-search.yaml` sub-root of an approved repo |

Containment is deliberate and costs nothing: everything under an approved root
is already indexable through that root, so a sub-root exposes strictly less. A
SIBLING is not approved — approving `~/Projects/foo` says nothing about
`~/Projects/foo-scratch`.

The hand-editable member of that union lives at:

```
~/.config/trusty-search/allowlist.toml   # macOS / Linux (XDG config dir)
```

An unapproved root is refused with `403` and a body carrying `root_path` and a
`remedy` string naming the command that would approve it. Removing a root from
the allowlist also stops it being served: warm-boot drops registry entries whose
root is no longer approved (the on-disk data is left alone, so re-approving
restores it on the next boot).

### Upgrading an existing install

On the first boot after this gate ships, the daemon adds every root it is
already serving to `allowlist.toml` — so nothing you have indexed stops being
indexed. It creates the file when absent and completes it when it already
exists but does not cover every registered root; a file left from before the
gate is a partial record of `index add` calls, not a policy the gate had ever
read. Roots the hard denylist refuses are NOT carried over and are logged at
`warn`. Review what was added with `trusty-search index list` and prune
anything you do not want indexed.

The pass runs once per install and records that in a `.grandfathered` stamp
beside `allowlist.toml`. After it has run, the file IS the policy: a root you
remove stays removed, and deleting the file entirely leaves you at default-deny
rather than re-seeding. Delete the stamp to let the pass run again.

### Format

```toml
# ~/.config/trusty-search/allowlist.toml

[[index]]
path = "/Users/me/Projects/myproj"
name = "myproj"            # optional; defaults to directory basename

[[index]]
path = "/Users/me/Projects/other"
exclude = ["target/", "node_modules/"]   # optional extra globs
extensions = ["rs", "ts"]               # optional explicit extensions
skip_kg = true                          # optional per-root KG skip
```

### Adding paths

The easiest way is the new `index add` subcommand, which writes the allowlist
and then calls the daemon:

```bash
# Add to allowlist and index in one shot
trusty-search index add ~/Projects/myproj --name myproj

# List all allowlisted roots
trusty-search index list
trusty-search index list --json    # machine-readable

# Index an already-approved root. This does NOT approve one — a root the
# table above does not approve is refused. `index add` is the approving verb.
trusty-search index ~/Projects/myproj --name myproj
```

You can also edit the TOML file by hand. Changes take effect on the next
`trusty-search index` or `POST /indexes` call for that path.

### Hard sensitive-path denylist

Even if a path is in the allowlist, these patterns are **always refused** and
cannot be overridden:

| Pattern | Reason |
|---------|--------|
| `/.ssh`, `/.aws`, `/.gnupg`, `/.kube` | Credential directories |
| `/.env`, `/secrets`, `/credentials` | Secret markers anywhere in the path |
| `/tmp/`, `/private/tmp`, `/var/folders` | Ephemeral directories |
| `/.config` | System config (often contains tokens) |
| `$HOME` itself, `~/Desktop`, `~/Downloads`, `~/Documents`, `~/Library` | Home top-level dirs |

The daemon returns HTTP 400 with a `{"error": "..."}` body when a denylist
pattern matches (a `403` means the root is safe but unapproved — a different
refusal). The error message names the matched pattern. There is no
environment-variable override for either the allowlist or the denylist.

One narrow exception, and only for the EPHEMERAL-directory rows (`/tmp`,
`/private/tmp`, `/var/folders`, `Library/Application Support`). Approve such a
root with:

```bash
trusty-search index add /var/folders/../scratch-repo --allow-sensitive-path
```

`POST /indexes` also accepts `"allow_sensitive_path": true`, but **it is not an
approval** — it relaxes the ephemeral-prefix rows and nothing else. A request
that sets it still needs the root approved by the table above, or it gets `403`.
Approval and denylist relaxation are separate axes:

| Root approved? | `allow_sensitive_path` | Temp-prefix root |
|---|---|---|
| no | `false` | `403` (not approved) |
| no | `true` | `403` (not approved) |
| yes | `false` | `400` (prefix denylist) |
| yes | `true` | registers |

## CLI

```bash
trusty-search start                                  # start HTTP daemon (background)
trusty-search start --data-dir <PATH>                # start with custom data dir (TRUSTY_DATA_DIR)
                                                     # enables isolated daemon instances; each instance
                                                     # gets its own data dir, port, and index registry
trusty-search start --no-auto-discover               # skip startup auto-discovery scan
                                                     # (also: TRUSTY_NO_AUTO_DISCOVER=1, or =true/yes/on)
                                                     # daemon serves only already-registered indexes
trusty-search service install --no-auto-discover     # macOS: bake the above into the launchd unit
                                                     # preserved on every later `service install`;
                                                     # `--auto-discover` turns the scan back on
trusty-search service restart                        # macOS: bootout + bootstrap that also stops a
                                                     # daemon detached from launchd on the unit's
                                                     # data dir, then checks /health reports this
                                                     # binary's version
trusty-search stop                                   # stop daemon (SIGTERM via PID lockfile)
trusty-search index [path] [--name <id>] [--force]   # register + index (primary command)
                                                     # updates settings on an existing allowlist
                                                     # entry; does NOT approve a new root
                                                     # auto-detects ./trusty-search.yaml
trusty-search index add <path> [--name <id>]         # approve a path for indexing (the approving verb)
       [--allow-sensitive-path]                      # …under an OS-temp / app-support prefix
trusty-search index list [--json]                    # list all allowlisted roots
trusty-search query <text> [--index <id>] [--top-k N] [--json]
trusty-search status                                 # daemon + index overview (alias: health)
trusty-search doctor [--fix]                         # 6-check diagnostic + auto-repair
trusty-search ui [--port N]                          # open web management UI in browser
trusty-search convert project|all [--dry-run]        # migrate from mcp-vector-search
trusty-search serve                                  # MCP stdio
trusty-search port                                   # print daemon port to stdout (bare: 7878)
trusty-search port --addr                            # print host:port (127.0.0.1:7878)
trusty-search port --json                            # print {"addr":"127.0.0.1","port":7878}
# Shell substitution idiom (stdout is clean — log lines go to stderr):
curl http://127.0.0.1:$(trusty-search port)/health
# Aliases preserved for backward compatibility:
trusty-search init [path]                            # alias for index
trusty-search reindex [path]                         # alias for index --force
```

### Clients and the socket

`query`, `doctor`, `monitor status` and `monitor indexes` reach the daemon over its Unix socket, not over HTTP (trusty-search 0.58.0). With no daemon answering they fail with an error naming the socket. The socket is `TRUSTY_SEARCH_SOCKET` when set, else `<TRUSTY_DATA_DIR>/trusty-search.sock`. `trusty-search start --socket <absolute path>` binds the daemon at a path you choose: the path must be absolute, a missing parent directory is created at `0700`, and an existing parent not at `0700` is refused. A command that auto-starts the daemon binds the same socket it polls.

Rust callers use `trusty_search::service::daemon_client::DaemonClient`; the HTTP `SearchClient` is removed. The `curl` examples and the `port` commands in this README address the HTTP listener, which is unchanged in 0.58.0.

## MCP tools

<!-- BEGIN GENERATED: mcp-tools -->
The MCP server registers **25 tools**. Authoritative source: `trusty_search::mcp::tools::tool_descriptors` —
this table is generated from it, not maintained by hand.

| Tool | Arguments | Summary |
|---|---|---|
| `add_root` | `index_id`, `roots` | Add one or more directory trees to an existing index, so one index covers several roots. |
| `chat` | `index_id`, `api_key?`, `history?`, `message?`, `model?`, `question?`, `top_k?` | Ask a natural-language question about the indexed codebase. |
| `console_metrics` | — | Return a ConsoleMetricsReport with daemon health and index aggregate statistics (index_count, warm_boot_degraded, index list with… |
| `create_index` | `id`, `root_path`, `exclude_globs?`, `extra_extensions?`, `follow_links?`, `office_file_max_bytes?`, `source_file_max_bytes?` | Register a new (empty) index. |
| `delete_index` | `index_id`, `delete_data?` | Delete a registered index and all its on-disk data. |
| `document_read` | `path`, `cached_only?`, `index_id?` | Read one document of this session's pinned index: the full text when its estimated tokens are at or under the summarizer's one limit… |
| `embed_missing` | `index_id`, `dry_run?` | Embed only the chunks of an index that have no vector, then settle its semantic stage. |
| `ensure_project` | `project_key`, `name`, `root`, `exclude?`, `profile?` | Find or create the one index of a trusty-mpm project and pin it for its group. |
| `get_call_chain` | `entry_point`, `direction?`, `full?`, `include_source?`, `index_id?`, `max_bytes?`, `max_depth?`, `project?` | Annotated call tree for a function entry point (issue #76). |
| `grep` | `pattern`, `case_insensitive?`, `context?`, `context_after?`, `context_before?`, `files_with_matches?`, `fixed_strings?`, `full?`, `glob?`, `index_id?`, `invert_match?`, `max_bytes?`, `max_count?`, `max_results?`, `multiline?`, `project?`, `word_regexp?` | Search indexed files using regex/literal patterns with ripgrep-compatible options. |
| `index_file` | `index_id`, `path`, `content` | Add or update one file in an index. |
| `index_status` | `index_id?`, `project?` | Get stats for an index (chunk count, root path). |
| `list_chunks` | `after?`, `full?`, `index_id?`, `limit?`, `max_bytes?`, `offset?`, `path_prefix?`, `project?` | Paginated enumeration of every chunk in an index (issue #54). |
| `list_indexes` | — | List all registered indexes on this daemon |
| `reindex` | `index_id`, `root_path?` | Trigger a full reindex of a collection (async, returns immediately) |
| `remove_file` | `index_id`, `path` | Remove a file's chunks from an index |
| `remove_files` | `index_id`, `dry_run?`, `path_prefix?`, `paths?` | Remove every file under a path prefix, or in a file list, from an index in one call. |
| `search` | `query`, `branch?`, `branch_boost?`, `branch_files?`, `compact?`, `exclude_archived?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Unified hybrid search (BM25+vector+KG+RRF) with mode-aware ranking (issue #77). |
| `search_all` | `query`, `branch?`, `branch_boost?`, `branch_files?`, `compact?`, `exclude_archived?`, `full?`, `full_content?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `max_fanout_concurrency?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `serial?`, `top_k?` | When in doubt, use this. |
| `search_health` | `index_id?` | Diagnose this session's search back-end (issue #5264). |
| `search_kg` | `query`, `compact?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `refine_query?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Explore code structure from a known seed — either a chunk_id (from a previous search result) or a symbol name. |
| `search_lexical` | `query`, `branch?`, `branch_boost?`, `branch_files?`, `compact?`, `exclude_archived?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Find code by exact symbol name, regex, or literal string. |
| `search_semantic` | `query`, `compact?`, `exclude_archived?`, `full?`, `index_id?`, `lexical_limit?`, `max_bytes?`, `mode?`, `path_prefix?`, `project?`, `repos?`, `ripgrep_fallback?`, `top_k?` | Find code by meaning, not by literal text. |
| `search_similar` | `file`, `function?`, `index?`, `top_k?` | Find chunks semantically similar to a given file/function via HNSW (issue #31) |
| `typeahead` | `query`, `index_id?`, `limit?`, `mode?`, `project?` | Fast per-keystroke autocomplete suggestions for an index. |
<!-- END GENERATED: mcp-tools -->

### `search_kg` — `refine_query` parameter

`search_kg` performs a graph-walk expanding the KG neighbourhood of each top
hit. When the seed chunk is a weak or wrong match, the unfiltered neighbourhood
can compound the error with unrelated results.

Pass an optional `refine_query` string to describe the target concept in
natural language. The daemon embeds both the `refine_query` and every
KG-expanded neighbour, then discards neighbours whose cosine similarity against
`refine_query` is below **0.4**. Surviving neighbours are re-ranked by cosine
score so the strongest semantic match appears first. Seeds from the primary
fused list are never filtered.

```json
{
  "tool": "search_kg",
  "index_id": "myproj",
  "query": "authenticate",
  "refine_query": "JWT token validation and expiry checking"
}
```

When `refine_query` is absent the behaviour is identical to the previous version
(fully backward-compatible).

### `index_status` — walk diagnostic fields

`GET /indexes/:id/status` (and the `index_status` MCP tool) now include four
fields that let operators diagnose why a reindex produced zero chunks:

| Field | Type | Description |
|-------|------|-------------|
| `last_walk_started_at` | `string \| null` | RFC 3339 timestamp of the most recent walk start |
| `last_walk_files_seen` | `number` | Files discovered by the walk (after gitignore/extension filtering) |
| `last_walk_files_skipped` | `number` | Directories skipped (gitignore, build artefacts, etc.) |
| `last_walk_error` | `string \| null` | Set when the walk found zero indexable files; describes probable cause |

These fields are populated every time a reindex task runs. On a healthy index
with chunks you will see `last_walk_error: null` and `last_walk_files_seen > 0`.

`last_walk_started_at: null` on an index reporting `chunk_count: 0` means
something different from all three of the above: **no walk has ever run for
this index in this daemon's lifetime**. That is a stuck index, not an empty
one — see below.

### `/health` — stuck (never-walked) indexes

| Field | Type | Description |
|-------|------|-------------|
| `indexes_stuck_empty` | `number` | Registered indexes whose lexical stage claims a walk is underway (`in_progress`) while none has ever been driven for them |
| `boot_reconcile.stuck_retried` | `number` | Indexes boot reconcile re-drove because they were in that state |

A non-zero `indexes_stuck_empty` forces the top-level `status` to `"degraded"`.

Read it alongside the walk diagnostics above: an index at `chunk_count: 0` with
`last_walk_started_at` **set** and `last_walk_error` describing zero indexable
files is a legitimately-empty corpus and is never counted here or re-driven. An
index at `chunk_count: 0` with `last_walk_started_at: null` has had no walk at
all — it is counted, and boot reconcile re-drives it with a **non-force**
reindex (incremental hash cache and staged-corpus carryover both apply, so
recovery never clears or rebuilds a corpus).

Note that `indexes` and `warmboot_summary.indexes_loaded` count registered
index *slots*, not populated ones — a daemon can report `222/222` loaded while
221 of those indexes hold no data. `indexes_stuck_empty` is the field that
distinguishes the two.

## Network-mounted deployments (EFS/NFS/SMB)

**`POST /indexes/:id/index-file` / `POST /indexes/:id/remove-file` (and the
equivalent `index_file` / `remove_file` MCP tools) are the officially
supported, stability-committed way to keep an index in sync when its root
lives on a network mount (EFS/NFS/SMB/CIFS) or in a build/serve-split
deployment** (an indexer box writes to shared storage; one or more serving
boxes only read + query it).

The native file watcher cannot be used there: inotify (Linux) and FSEvents
(macOS) are local-host kernel mechanisms that cannot observe a write made by a
*different* host onto a shared mount — this is an OS-level limitation, not a
bug in this crate. The daemon detects a network-mounted
index root at watcher-start time and refuses to start the watcher for that
index (rather than starting it and silently never firing), surfacing the
condition on `GET /health` (`indexes_watcher_network_degraded`) and
`GET /indexes/:id/status` (`watcher.network_mount_degraded` +
`watcher.degraded_reason`) so it is visible without tailing logs.

Drive an index on a network mount by calling `index-file`/`remove-file`
(directly, or via the MCP tools) from whatever process already knows what
changed on your side — `git diff` on pull, a CI job's own change manifest, or
a local-side build hook. See [CLAUDE.md](./CLAUDE.md)'s endpoint catalogue
("Supported network-mount pattern" under `POST /indexes/:id/remove-file`) for
the full request/response shapes and a worked example script.

## Stack

| Component       | Choice                                              |
|-----------------|-----------------------------------------------------|
| Language        | Rust 2021                                           |
| Async runtime   | tokio (full features)                               |
| Transport       | JSON-RPC 2.0 on a Unix socket; axum 0.8 types only  |
| Vector store    | usearch 2.25 (HNSW, in-memory, `Arc<RwLock<>>`)     |
| Embeddings      | fastembed 5.x (ONNX, all-MiniLM-L6-v2 INT8, 384-dim)|
| Lexical         | Custom BM25 (zero-dep port, camelCase splitting)    |
| KV store        | redb 2.6                                            |
| Knowledge graph | petgraph 0.6 (`SymbolGraph`)                        |
| File watching   | notify 6 + notify-debouncer-mini 0.4 (500 ms)       |
| Code parsing    | tree-sitter 0.26 (14 grammars)                      |
| Concurrency     | dashmap 5, lru 0.12, rayon 1                        |
| HTTP client     | reqwest 0.12 (rustls-tls)                           |
| CLI             | clap 4 (derive)                                     |
| UI              | Svelte 5, embedded via `include_dir!`               |
| Hashing         | sha2 (incremental reindex fingerprints)             |

## Troubleshooting

**Daemon won't start**

Run `trusty-search doctor` for a 6-check diagnostic. Common causes:
- Another daemon already running: `trusty-search stop` then `trusty-search start`
- Stale PID lockfile: `trusty-search doctor --fix` removes it automatically
- Less than 16 GB RAM: the daemon performs a hard RAM check and exits with an actionable error. Set `TRUSTY_SKIP_RAM_CHECK=1` in the daemon environment to bypass for small workloads; not recommended on large corpora (risk of OOM during indexing)

**High GPU load during indexing**

During an initial index or reindex, embedding is the GPU-heavy stage — `btop` (or Activity Monitor → GPU) shows the load, and the search dashboard's per-collection panel can pause embedding.

**Embedder stuck on "initializing"**

The ONNX Runtime initializes the model on first start and may take 30–60 seconds on slower machines. If it hangs indefinitely, increase the timeout:

```bash
TRUSTY_EMBEDDER_INIT_TIMEOUT_SECS=120 trusty-search start
```

**High memory usage during reindex**

The daemon has a soft RSS ceiling (`TRUSTY_MEMORY_LIMIT_MB`). When hit, it skips remaining batches and logs a warning. Already-committed chunks stay searchable. To lower pressure:

```bash
TRUSTY_MEMORY_LIMIT_MB=2048 trusty-search start
```

Or wait for the soft cap to trip — the partial index is usable immediately.

**Reindex produced zero chunks**

If `index_status` shows `chunk_count: 0` after a reindex, check the walk
diagnostic fields:

```bash
# Via CLI (pipe through jq if available)
trusty-search status --index myproj

# Via HTTP
curl http://127.0.0.1:<port>/indexes/myproj/status | jq .
```

Look for `last_walk_error`. Common causes and fixes:

| `last_walk_error` message | Cause | Fix |
|--------------------------|-------|-----|
| `root path does not exist: /…` | Index was registered with a path that no longer exists | Re-register with the correct path: `trusty-search index /new/path --name myproj` |
| `walk produced zero files … check gitignore rules` | All discovered files were excluded by `.gitignore`, extension allow-list, or `path_filter` | Check `.gitignore` for overly broad rules; ensure at least one supported extension (`.rs`, `.py`, `.ts`, etc.) exists under the root path |
| `… nothing was replaced, the index keeps its stored chunks` | A reindex found zero files, and the run was forced, or the root or a directory under it could not be read (unmounted, no permission, I/O error) | Restore access or fix the filters, then reindex. To empty the index on purpose, run `trusty-search index remove` and register it again |

If `last_walk_error` is `null` but `chunk_count` is still 0, the walk found
files but the chunker produced no output — this usually means all files are
binary or exceed the size limit. Check `RUST_LOG=debug trusty-search start` for
per-file warnings.

**Port conflict**

The daemon auto-selects a free port on each start. The live port is written to:
- macOS: `~/Library/Application Support/trusty-search/port.lock`
- Linux: `$XDG_DATA_HOME/trusty-search/port.lock`

If `trusty-search status` reports the wrong port, stop and restart the daemon.

**Device flag not persisting across restarts**

Use `trusty-search start --device cpu` to force CPU mode. The flag is persisted to `daemon.env` so it survives daemon restarts.

**Indexes not restored on macOS launchd warm-boot (TCC / Full Disk Access)**

When the daemon is supervised by launchd and index data lives on an external
or removable volume (e.g. `/Volumes/SSD1`), macOS TCC may deny the agent
access to that volume. Each per-index restore attempt is bounded by a timeout
(default 10 s, configurable via `TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS`). On
timeout, the daemon logs a warning like:

```
warm-boot: index 'myproj' restore TIMED OUT (>10s) — path /Volumes/SSD1/...
is on an external/removable volume. Under launchd this is typically a TCC denial.
HINT: grant Full Disk Access to the launchd agent in
System Settings → Privacy & Security → Full Disk Access
```

and skips that index. The daemon still starts and serves all accessible indexes.
To fix:

1. **Grant Full Disk Access** to the launchd agent binary in
   System Settings → Privacy & Security → Full Disk Access.
2. **Or move the index data** off the external volume:
   `trusty-search index /local/path --name myproj`
3. **Or increase the timeout** if the volume is slow but accessible:
   add `TRUSTY_WARMBOOT_INDEX_TIMEOUT_SECS=30` to the launchd plist `EnvironmentVariables`.
4. **Or run `trusty-search` manually** (not via launchd) from your terminal.
   macOS TCC applies different access rules to interactive processes vs. launchd
   agents — running the daemon from a terminal shell typically has the same
   filesystem access as your user account, without the launchd TCC restriction.
   ```bash
   # Stop the launchd agent first, then start manually:
   launchctl bootout gui/$(id -u) ~/Library/LaunchAgents/com.trusty.search.plist
   trusty-search start --foreground
   ```
   The label is `com.trusty.search` — not `com.trusty.trusty-search`, which
   older installers wrote and which `trusty-search service install` now evicts.
   Note: indexes restored when running manually will NOT be available when the
   daemon is later restarted via launchd unless Full Disk Access is granted.

The same TCC restriction can affect Linux systemd deployments on mount points
that require specific permissions — grant the service user read access to the
data directory.

**Watcher never fires / saves aren't picked up on a network mount (EFS/NFS/SMB)**

This is expected — see [Network-mounted deployments](#network-mounted-deployments-efsnfssmb--issue-3408)
above. Check `GET /health`'s `indexes_watcher_network_degraded` or
`GET /indexes/:id/status`'s `watcher` field; a network-mounted root never gets
a live watcher by design. Drive updates via `POST /indexes/:id/index-file` /
`POST /indexes/:id/remove-file` instead.

## Architecture and HTTP API

See [CLAUDE.md](./CLAUDE.md) for the full HTTP endpoint catalogue, query
pipeline, multi-request design, memory tuning reference, and release process.

## Documentation

- [CLAUDE.md](./CLAUDE.md) — full architecture + HTTP API reference
- [CHANGELOG.md](./CHANGELOG.md) — release history
- [docs/trusty-search/examples/trusty-search.yaml](../../docs/trusty-search/examples/trusty-search.yaml) — multi-index repo config
- [docs/trusty-search/research/](../../docs/trusty-search/research/) — design + comparison documents

## License

Licensed under the [MIT License](./LICENSE).
