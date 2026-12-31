# Workspace Package and Code Map

This page maps the workspace's human-facing documentation to the code that
defines each package. It deliberately does not copy package versions: run
`cargo metadata --no-deps --format-version 1` for the live package set,
versions, publishability, and targets.

For what each crate does and how to configure it, ask the Architect or read its
`trusty-tools` skill (`content/instructions/architect/skills/trusty-tools.md`).

## Sources of truth

- Root `Cargo.toml`: workspace membership and shared dependency policy.
- `crates/<directory>/Cargo.toml`: package name, version, publishability, and
  build targets.
- `crates/<directory>/src/`: implemented behavior and public Rust API.
- `crates/<directory>/README.md`: package entry point and runnable usage.
- `docs/specs/README.md`: catalog of workspace behavior contracts and their
  implementation owners.
- Source-level `# Spec References` blocks: the mechanically checked mapping
  from code back to governing spec sections.

## Top-level packages

| Package | Code | Primary targets | Documentation |
|---|---|---|---|
| `tc-services` | [`crates/tc-services/`](../../crates/tc-services/) | library | [crate README](../../crates/tc-services/README.md), [extended docs](../tc-services/README.md) |
| `trusty-agents-common` | [`crates/trusty-agents-common/`](../../crates/trusty-agents-common/) | library | [crate README](../../crates/trusty-agents-common/README.md), [extended docs](../trusty-agents-common/README.md) |
| `trusty-analyze` | [`crates/trusty-analyze/`](../../crates/trusty-analyze/) | library, `trusty-analyze` | [crate README](../../crates/trusty-analyze/README.md), [extended docs](../trusty-analyze/README.md) |
| `trusty-assistants` | [`crates/trusty-assistants/`](../../crates/trusty-assistants/) | library, `ta`, `tagent` (one-release alias); formerly `trusty-agents` (#11632) | [crate README](../../crates/trusty-assistants/README.md), [extended docs](../trusty-assistants/README.md) |
| `trusty-architect` | [`crates/trusty-architect/`](../../crates/trusty-architect/) | library — leaf crate for the trusty-mpm Architect: tmux access behind a trait and the guarded send path; never depends on `trusty-mpm` (#9171) | [crate README](../../crates/trusty-architect/README.md) |
| `trusty-channels` | [`crates/trusty-channels/`](../../crates/trusty-channels/) | library, `slack-mcp`, `telegram-mcp` | [crate README](../../crates/trusty-channels/README.md) |
| `trusty-code` | [`crates/trusty-code/`](../../crates/trusty-code/) | library, `tcode` | [crate README](../../crates/trusty-code/README.md), [extended docs](../trusty-code/README.md) |
| `trusty-code-gui` | [`crates/trusty-code-gui/`](../../crates/trusty-code-gui/) | library, `trusty-code-gui` | [crate README](../../crates/trusty-code-gui/README.md) |
| `trusty-code-tui` | [`crates/trusty-code-tui/`](../../crates/trusty-code-tui/) | library | [crate README](../../crates/trusty-code-tui/README.md) |
| `trusty-common` | [`crates/trusty-common/`](../../crates/trusty-common/) | library, supporting binaries | [crate README](../../crates/trusty-common/README.md), [extended docs](../trusty-common/README.md) |
| `trusty-computer` | [`crates/trusty-computer/`](../../crates/trusty-computer/) | library, `trusty-computer`, `trusty-computer-mcp`; `publish = false` — macOS broker and stdio MCP server that lets local agents drive one operator-granted app through a bounded cua-driver daemon | [crate README](../../crates/trusty-computer/README.md) |
| `trusty-connectors` | [`crates/trusty-connectors/`](../../crates/trusty-connectors/) | library, `okf-adapter-gmail`, `okf-adapter-gdocs`; `publish = false`; the trusty-okf import adapter programs, which hold the Google credential (#10746) | [`CHANGELOG.md`](../../crates/trusty-connectors/CHANGELOG.md) |
| `trusty-console` | [`crates/trusty-console/`](../../crates/trusty-console/) | library, `trusty-console` | [crate README](../../crates/trusty-console/README.md), [extended docs](../trusty-console/README.md) |
| `trusty-crate-contracts` | [`crates/trusty-crate-contracts/`](../../crates/trusty-crate-contracts/) | test-only, never published — the home for tests spanning two production crates (#8341) | [crate README](../../crates/trusty-crate-contracts/README.md) |
| `trusty-daemon-common` | [`crates/trusty-daemon-common/`](../../crates/trusty-daemon-common/) | library — peer uid check, owner-only files, Developer ID signing, launchd plist and audit-log rotation shared by `trusty-browser` and `trusty-computer` (#11692) | [crate README](../../crates/trusty-daemon-common/README.md) |
| `trusty-delegation-guard` | [`crates/trusty-delegation-guard/`](../../crates/trusty-delegation-guard/) | library (`types` feature only) — wire types for the SHADOW delegation guard (#10892) | [crate README](../../crates/trusty-delegation-guard/README.md) |
| `trusty-embedderd` | [`crates/trusty-embedderd/`](../../crates/trusty-embedderd/) | library; bundled binary target is owned by `trusty-search` | [crate README](../../crates/trusty-embedderd/README.md), [extended docs](../trusty-embedderd/README.md) |
| `trusty-embedderd-py` | [`crates/trusty-embedderd-py/`](../../crates/trusty-embedderd-py/) | library; launcher binary target is owned by `trusty-search` | [crate README](../../crates/trusty-embedderd-py/README.md) |
| `trusty-events` | [`crates/trusty-events/`](../../crates/trusty-events/) | library, `trusty-events` daemon binary — internal 0.x with no stability promise for its Rust API; no other crate links it; the wire contract lives in `trusty-common::control_bus`; not published to crates.io, so `tctl install` and `tctl upgrade` skip it (#10130); `tctl start trusty-events` writes its LaunchAgent (#10042) ([ADR-0065](../adr/0065-trusty-events-process-placement.md)) | [crate README](../../crates/trusty-events/README.md), [ADR-0065](../adr/0065-trusty-events-process-placement.md) |
| `trusty-filer` | [`crates/trusty-filer/`](../../crates/trusty-filer/) | library; `publish = false`; plan, apply and undo for directory trees (#14734) | [crate README](../../crates/trusty-filer/README.md) |
| `trusty-gworkspace` | [`crates/trusty-gworkspace/`](../../crates/trusty-gworkspace/) | library, `trusty-gworkspace-mcp` | [crate README](../../crates/trusty-gworkspace/README.md), [extended docs](../trusty-gworkspace/README.md) |
| `trusty-installer` | [`crates/trusty-installer/`](../../crates/trusty-installer/) | library, `trusty-installer`, `tctl` | [crate README](../../crates/trusty-installer/README.md) |
| `trusty-markdown` | [`crates/trusty-markdown/`](../../crates/trusty-markdown/) | library, `trusty-markdown` | [crate README](../../crates/trusty-markdown/README.md), [extended docs](../trusty-markdown/README.md) |
| `trusty-mcp` | [`crates/trusty-mcp/`](../../crates/trusty-mcp/) | library | [crate README](../../crates/trusty-mcp/README.md) |
| `trusty-memory` | [`crates/trusty-memory/`](../../crates/trusty-memory/) | library, `trusty-memory`, compatibility bridge | [crate README](../../crates/trusty-memory/README.md), [extended docs](../trusty-memory/README.md) |
| `trusty-mpm` | [`crates/trusty-mpm/`](../../crates/trusty-mpm/) | library, `tm`, `trusty-mpm` | [crate README](../../crates/trusty-mpm/README.md), [extended docs](../trusty-mpm/README.md) |
| `trusty-okf` | [`crates/trusty-okf/`](../../crates/trusty-okf/) | library, `trusty-okf`; `publish = false`; replaced `trusty-kb` (#10746) | [`CHANGELOG.md`](../../crates/trusty-okf/CHANGELOG.md) |
| `trusty-progress` | [`crates/trusty-progress/`](../../crates/trusty-progress/) | library | [crate README](../../crates/trusty-progress/README.md) |
| `trusty-publish-guard` | [`crates/trusty-publish-guard/`](../../crates/trusty-publish-guard/) | library, `publish-guard` | [crate README](../../crates/trusty-publish-guard/README.md) |
| `trusty-review` | [`crates/trusty-review/`](../../crates/trusty-review/) | library, `trusty-review` | [crate README](../../crates/trusty-review/README.md) |
| `trusty-search` | [`crates/trusty-search/`](../../crates/trusty-search/) | library, `trusty-search`, bundled `trusty-embedderd` and `trusty-embedderd-py` | [crate README](../../crates/trusty-search/README.md), [extended docs](../trusty-search/README.md) |
| `trusty-secrets` | [`crates/trusty-secrets/`](../../crates/trusty-secrets/) | library, `trusty-secrets` (on-demand socket server) | [crate README](../../crates/trusty-secrets/README.md), [extended docs](../trusty-secrets/README.md) |
| `trusty-sld-lint` | [`crates/trusty-sld-lint/`](../../crates/trusty-sld-lint/) | library, `sld-lint` | [crate README](../../crates/trusty-sld-lint/README.md) |

## External tools

`tga` (binary `tga`) and `trusty-audit` (binaries `trusty-audit`, `taudit`,
plus the `trusty-audit-ui` desktop client) build, release and publish from
[bobmatnyc/trusty-git-analytics](https://github.com/bobmatnyc/trusty-git-analytics);
trusty-tools does not publish them (owner ruling 2026-09-28).
The installer's external-tool table
(`crates/trusty-installer/src/download/external.rs`) routes their prebuilts
to that repo's GitHub releases. `tctl install tga` still installs `tga`, with
`cargo install` from crates.io as the fallback; `tctl install` does not take
`trusty-audit` by name.

## Consolidated former packages

The formerly separate `trusty-symgraph`, `trusty-rpc`, `trusty-tickets`,
`trusty-mcp-core`, `trusty-embedder`, `trusty-memory-core`, and
`trusty-monitor-tui` directories no longer exist. Their surviving capabilities
live primarily behind `trusty-common` features. MCP protocol primitives were
later extracted again into the standalone `trusty-mcp` package by
[ADR-0040](../adr/0040-trusty-mcp-services-absorbs-trusty-gworkspace.md).
There is no `trusty_common::mcp` compatibility re-export; the memory client is
`trusty_common::memory_rpc`. The `trusty-memory-core` engine is the exception:
it lived in trusty-common's `memory-core` feature until #9271 moved it into
`trusty-memory` as `trusty_memory::engine`.

## Runtime relationships

Cargo metadata describes compile-time edges only. The most important runtime
relationships are:

- `trusty-analyze` reads indexed corpora from a running `trusty-search` service.
- `trusty-mpm` provisions `trusty-search` and `trusty-memory` into managed
  sessions; the installer's dependency graph encodes those requirements.
- `trusty-review` uses `trusty-search` and invokes `trusty-analyze` on demand for
  review context.
- `trusty-console` discovers local services and presents their UI and health
  surfaces without becoming their behavior owner.

Check the owning crate README and source before changing any runtime edge.
