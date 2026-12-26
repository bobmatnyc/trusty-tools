# trusty-mpm — documentation

Unified [MPM](https://trustytools.dev/tools/trusty-mpm#mpm--multi-agent-project-manager)
platform — one crate (`crates/trusty-mpm`) with two identically-
behaving `[[bin]]` targets, `tm` and `trusty-mpm`. There is no separate
daemon binary: long-running daemon mode is the `tm daemon` / `trusty-mpm
daemon` subcommand of that same binary, and the TUI (`tm tui`) and Telegram
bot (`tm telegram`) are subcommands too, not standalone executables. There
is no desktop GUI (the Tauri client was retired, #7964). Docs covering any surface live here.

## Historical product baseline

The [**`spec/`**](spec/) set records an earlier product model. Use the
[crate README](../../crates/trusty-mpm/README.md), workspace behavior contracts,
and source for current behavior:

- [spec/README.md](spec/README.md) — index, status legend, reading order, and the
  trusty-agents relationship.
- [spec/PRD.md](spec/PRD.md) — vision, personas, status-tagged functional
  requirements grouped by surface.
- [spec/ARCHITECTURE.md](spec/ARCHITECTURE.md) — multi-binary topology,
  single-daemon coordination, MCP framing, HTTP API, filesystem layout.
- [spec/COMPONENTS.md](spec/COMPONENTS.md) — per-binary and per-subsystem specs.

## Layout

This product has the following extended documentation:

| Subdir | Contents |
|--------|----------|
| [`regression-testing/`](regression-testing/) | Versioned performance/quality snapshots, baseline measurements, alternate-corpus baselines. |
| [`research/`](research/) | Investigation docs, audits, decision documents. |
| [`sessions/`](sessions/) | Engineering-session summaries — narrative + reasoning. |

## Status

Foundational design docs live under [`research/`](research/):

- [Product Requirements Document (reconstructed)](research/prd-2026-05-29.md)
- [Architecture & technical specification (reconstructed)](research/architecture-spec-2026-05-29.md)
- [`tm services` discovery spec](research/tm-services-discovery-spec-2026-05-28.md) (historical: its port-7878 HTTP probe for trusty-search is superseded by the Unix-socket probe, #9543, trusty-mpm 1.8.0)

New current requirements belong in the workspace behavior-contract catalog;
dated benchmarks, research, and session summaries stay in their evidence
directories.
