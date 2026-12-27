# Behavior-Contract Specs

This directory holds the **workspace-wide engineering specs** for trusty-tools.

## What is a spec?

A spec is a **behavior contract**: it states *what* a subsystem does — its
inputs, outputs, pre/postconditions, error behavior, and the rationale behind
the design — without prescribing the implementation. Specs are engineering-owned
and complement the product-facing PRDs: a PRD says *why* and *for whom*; a spec
says *what the code must do*.

Each spec carries a `DOC-N` document number and one or more stable spec IDs in
the `SPEC-{SUBSYSTEM}-{NN}~{rev}` grammar (e.g. `SPEC-CONFORMANCE-01~draft`).
Every governed section anchors its ID with a `{#SPEC-…}` heading marker so that
any source artifact — code in any language, config, or a Markdown document — can
link to it via the [Spec-Linked Documentation (SLD)][sld] standard (canonical:
[DOC-38](./spec-linked-documentation.md)), and a conforming resolver (e.g.
trusty-common's `intent_source`) can resolve a changed file back to the section
that governs it.

## Policy

**New documentation in this repository follows [DOC-38 — Spec-Linked
Documentation (SLD)](./spec-linked-documentation.md).** New specs use scan-before-claim
`DOC-N` numbering, the bold-field header block, and `{#SPEC-…}` anchors (DOC-38 §4);
a source artifact that links to a spec declares it in its native idiom — `spec_refs:`
YAML frontmatter for Markdown (§2.5), a `# Spec References` comment/docstring block for
code (§3). The `sld-lint` gate (`scripts/check_sld.sh`, run in CI and as a pre-commit
hook) enforces that every declared reference resolves and that opted-in specs conform;
existing specs are grandfathered while the retrofit lands (§10 F5/F6). See DOC-38 for the
normative grammar — this note does not restate it.

## Spec catalog

| DOC | Spec ID | Title | Subsystem |
|-----|---------|-------|-----------|
| DOC-13 | `SPEC-TUI-COORD-01~draft` | [Coordinator TUI (`tm coordinator`)](./tui-coordinator.md) | trusty-mpm — TUI / coordinator |
| DOC-14 | `SPEC-SM-AGENT-01~draft` | [Session Manager (SM) Agent](./session-manager-agent.md) | trusty-mpm — daemon / session-manager agent |
| DOC-15 | `SPEC-CONFORMANCE-01~draft` … `-03~draft` | [Intent / Method Conformance](./intent-conformance.md) | cross-crate — trusty-mpm + trusty-review + trusty-common |
| DOC-16 | `SPEC-SM-TUI-01~draft` | [Interactive Sessions TUI (`tm sessions tui`)](./sessions-tui-interactive.md) | trusty-mpm — TUI / sessions |
| DOC-17 | `SPEC-HARNESS-01~draft` | [Autonomous Multi-Session Managed Harness Runner](./harness-runner-vision.md) | trusty-mpm — harness runner / provisioning |
| DOC-18 | `SPEC-METACODING-01~draft` | [Metacoding — the trusty-tools product north-star](./metacoding-vision.md) | trusty-tools — product vision (cross-crate) |
| DOC-19 | `SPEC-TELUI-01~draft` | [TELUI: the Telegram UI for trusty-mpm](./telui-telegram-ui.md) | trusty-mpm — control surface / Telegram |
| DOC-20 | `SPEC-CHAT-CORE-01~draft` | [Chat-Core: the shared command nucleus](./chat-core.md) | trusty-mpm — control surface / shared client |
| DOC-21 | `SPEC-HARNESS-UNDERSTANDING-01~draft` | [Harness Understanding](./harness-understanding.md) | trusty-agents-common + trusty-mpm |
| DOC-22 | `SPEC-MULTIREPO-01~draft` | [Multi-Repo Session Routing](./multi-repo-session-routing.md) | trusty-mpm — session-manager / routing |
| DOC-23 | `SPEC-AUTONOMY-AUTO-01~draft` … `-08~draft` | [Learned-Autonomy Auto-Answer](./learned-autonomy-auto-answer.md) | trusty-mpm — decision-adjudication / autonomy |
| DOC-24 | `SPEC-STANDALONE-MPM-01~draft` … `-08~draft` | [Standalone Managed `trusty-mpm` Driver](./standalone-managed-trusty-mpm.md) | trusty-mpm — standalone driver / managed config |
| DOC-25 | `SPEC-VOICE-01~draft` … `-08~draft` | [trusty-voice — Streaming Voice Interface to the Coding Agent](./trusty-voice.md) | trusty-voice (new) — voice client / trusty-mpm chat surface |
| DOC-26 | `SPEC-SESSCTL-01~draft` | [trusty-mpm alpha-1 unified project/session control plane](./trusty-mpm-alpha-1-control-plane.md) | trusty-mpm — control plane / session manager |
| DOC-27 | `SPEC-MCPSVC-01~draft` … `-07~draft` | [trusty-mcp-service — Unified Native Sidecar Services via MCP-A](./SPEC-MCPSVC-01-trusty-mcp-service.md) | trusty-mcp-service (new) — gworkspace / slack / telegram domains / MCP-A gateway |
| DOC-28 | `SPEC-SELFAWARE-01~draft` … `-04~draft` | [trusty-mpm Self-Awareness and Instruction-Load Verification](./trusty-mpm-self-awareness.md) | trusty-mpm — identity / instruction pipeline; trusty-memory — prompt-facts |
| DOC-29 | `SPEC-MPM-BEHAVIOR-01~draft` … `-06~draft` | [Primary trusty-mpm Harness Behaviors — Conformance Matrix](./mpm-behavior-conformance.md) | trusty-mpm — behavior conformance / cross-spec verification |
| DOC-30 | `SPEC-PM-01~draft` | [Project Manager: Vision & Lifecycle Orchestrator](./DOC-30-project-manager-vision.md) | trusty-mpm — project-level orchestration / user-facing surface |
| DOC-31 | `SPEC-PROVISION-01~draft` … `-08~draft` | [SYSTEM vs PROJECT Agents & Skills — Provisioning, In-Project Migration, Requirement-Driven Pulls](./system-project-agents-skills.md) | trusty-mpm — content provisioning / agent + skill deploy pipeline |
| DOC-32 | `SPEC-TOOLPROXY-01~draft` | [Live Tool-Output Interception Seam for Native `tm` Sessions](./tool-output-interception-seam.md) | trusty-mpm / trusty-agents — MCP tool-output proxy / live token compression |
| DOC-33 | `SPEC-METALOG-01~draft` … `-04~draft` | [tm Meta-Harness Logging — Per-Delegation Observability, Verbosity CLI, and Log Pruning](./tm-meta-harness-logging.md) | trusty-mpm — observability / CLI / log retention |
| DOC-35 | `SPEC-PROJCTL-01~draft` … `-08~draft` | [`tm project`: Deterministic Project/Session Control Plane (CLI + Multipane TUI)](./tm-project-control-plane.md) | trusty-mpm — control plane / CLI / TUI / daemon API |
| DOC-36 | `SPEC-TMMGR-01~approved` … `-06~approved` | [`tm manager`: Layer-3 Chat-Based Portfolio Project Manager](./tm-manager-vision.md) | trusty-mpm — daemon / inference layer / external channels |
| DOC-38 | `SPEC-SLD-01~draft` … `-03~draft` | [Spec-Linked Documentation (SLD): A Language-Agnostic Source↔Spec Reference Standard](./spec-linked-documentation.md) | documentation standard — repository/language-agnostic (informative reference: trusty-common `intent_source`) |
| DOC-39 | `SPEC-TCUI-01~draft` … `-09~draft` | [trusty-code Harness UI: Context-First Interactive Surface](./trusty-code-harness-ui.md) | trusty-code — API surface (JSON-RPC + events); SPA (web/Tauri) client downstream |
| DOC-40 | `SPEC-BGATTACH-01~draft` … `-07~draft` | [Durable Background Agents: Exclusive Attach/Detach Semantics](./durable-background-agents.md) | trusty-mpm — daemon / session-manager / agent delegation; trusty-code — session registry / task executor (cross-crate) |
| DOC-41 | `SPEC-AGENTFW-01~draft` … `-06~draft` | [Eve-Style Agent Framework for trusty-agents](./trusty-agents-eve-style-agents-spec.md) | trusty-agents — agent definition / runtime / tool-calling / memory |
| DOC-45 | `SPEC-CREDAUTH-01~draft` … `-11~draft` | [The Credential Authority Model: Principals, Scoping, Revocation, Audit, and the Sub-Agent Boundary](./DOC-45-credential-authority-model.md) | `trusty-common` — the authority (principal, `CredentialRef`, ACL default-deny, revocation, audit, delivery, at-rest storage); `trusty-agents` — assistant/sub-agent principals, MCP delivery, routed-shell environment scrubbing; `trusty-code` — service principals. Cross-product per owner decision ("#4040 yes for agents and code"). Decision record: [ADR-0026](../adr/0026-credential-grants-do-not-survive-delegation.md) |
| DOC-46 | `SPEC-ADR-01~draft` | [Architecture Decision Records (ADR) as First-Class Documentation Artifact](./DOC-46-adr-standard.md) | trusty-tools ADR rules (CI gate, per-crate decision dirs, ADR-0001..0013 exemption); generic standard in `content/skills/tm-adr/references/adr-standard.md` |
| DOC-47 | `SPEC-EVTING-01~draft` … `-04~draft` | [External Event Ingestion — Webhooks & Connector Push](./DOC-47-external-event-ingestion.md) | trusty-agents-common — event seam; trusty-mpm — webhook ingress + goal store; trusty-console — Tailscale Funnel binding |
| DOC-48 | `SPEC-WS-01~draft` … `-09~draft` | [tcode Workstreams: Durable Named Work Aggregation](./DOC-48-tcode-workstreams.md) | trusty-code — activation-lock exclusivity model, multi-client attach transport (shared with trusty-agents #3052), RPC/REST/CLI surfaces |
| DOC-50 | `SPEC-TTUI-01~draft` … `-09~draft` | [trusty-code Interactive TUI: Claude Code Clone over Shared REPL Layer](./DOC-50-tcode-tui-claude-code-clone.md) | trusty-code — interactive terminal UI thin client; trusty-code-tui shared crate (ratatui REPL extraction from trusty-agents) |
| DOC-51 | `SPEC-TCPLUGIN-01~draft` | [trusty-code Claude Code Plugin Support, Phase 1: Local-Directory Agents + Skills](./DOC-51-tcode-plugin-support-phase1.md) | trusty-code — agent/skill catalog, discovery, dispatch |
| DOC-52 | `SPEC-SHAREDWS-01~draft` … `-06~draft` | [Workstream, Task, and Session: The Canonical Cross-Product Glossary](./DOC-52-shared-workstream-definition.md) | trusty-mpm, trusty-code, trusty-agents, trusty-memory — **AUTHORITATIVE for the terms _workstream_, _task_, and _session_ repository-wide** (a workstream contains many tasks; many sessions attach over its lifetime, one active at a time; trusty-mpm's session ≡ workstream is a sanctioned permanent exception). Also carries workstream lifecycle + resource governance (caps, scope-overlap, reclamation), and reconciles DOC-39/DOC-48/DOC-54 |
| DOC-53 | `SPEC-WSCLAIM-01~draft` … `-04~draft` | [Workstream Claim-Drawer Convention: Cross-Workstream Coordination via trusty-memory](./DOC-53-workstream-claim-drawer-convention.md) | trusty-memory — attribution / drawer conventions; trusty-mpm — PM dispatch protocol |
| DOC-54 | `SPEC-AGENTS-01~draft` … `-08~draft` | [Trusty Agents Product Specification](./trusty-agents-product-spec.md) | trusty-agents — product vision / agent model / eventstream processing / GUI |
| DOC-55 | `SPEC-OKGIMPORT-01~draft` … `-07~draft` | [Universal OKG Importer: Any File Type, Any Connectable System, Assistant-Driven](./okg-universal-importer.md) | trusty-kb — format extraction / connector framework / ingest engine; trusty-agents — connector adapters, assistant-facing tools, deterministic CLI surface |
| DOC-56 | `SPEC-AGENTSYNC-01~draft` … `-07~draft` | [Agent Configuration Sync: The `trusty-agents-agents` Private Monorepo](./trusty-agents-agents-sync.md) | trusty-agents — agent configuration lifecycle, provisioning merge (subsumes #3844), multi-machine sync |
| DOC-57 | `SPEC-AGENTCFG-01~draft` … `-09~draft` | [Five-Section Agent Configuration: Personality / Knowledge / Skills / Listeners / Permissions](./agent-config-five-sections.md) | trusty-agents — agent configuration model, capability declaration (tool→skill wrapping), permissions surface, GUI config pane (**supersedes DOC-54 §5**) |
| DOC-58 | `SPEC-KDIDX-01~draft` … `-06~draft` | [Knowledge Section Addendum: K-d Attached Search Indexes](./DOC-58-knowledge-kd-attached-indexes.md) | trusty-agents — Knowledge section (DOC-57 §4) fourth sub-surface, `tools.search_indexes` config; trusty-search — arbitrary attached indexes (**extends DOC-57 §4 and amends #3935's scope; edits neither in place**) |
| DOC-59 | `SPEC-PMINSTR-01~draft` … `-12~draft` | [Instruction Authority, Compilation, Workflow, and Consistency](./SPEC-PMINSTR-01-p1-p2-instruction-restructure.md) | trusty-mpm instruction pipeline and its cross-product consumers; includes current compilation/provenance (§11) and workflow/ticketing/version-control ownership (§12) — #4071, #5202, #5206 |
| DOC-60 | `SPEC-AGENTBUS-01~draft` | [Unified Agent Communication: User ↔ Assistant, Assistant ↔ Sub-Agent, Assistant ↔ Assistant](./DOC-60-bus-based-agent-messaging.md) | trusty-mpm (bus host, daemon) — trusty-agents (assistants, sub-agents, ctrl) — trusty-channels (Slack/Telegram/etc.) — trusty-memory (consolidation target) — trusty-search (index target) |
| DOC-61 | `SPEC-AGENTSTD-01~draft` | [Canonical Agent Standard: A Shared Source Model for trusty-mpm, trusty-code, and trusty-agents](./DOC-61-canonical-agent-standard.md) | cross-crate — trusty-mpm (source model owner today), trusty-code (per-product builder, prospective), trusty-agents (assistant/sub-agent split, `agents::config`) |
| DOC-62 | `SPEC-STYLE-01~draft` … `-10~draft` | [Style Modes for Coding Delegation: `hack` / `vibe` / `engineer`](./DOC-62-style-modes-coding-delegation.md) | cross-crate — trusty-agents (delegation surface, `HandoffContext`, preamble carriage); trusty-code (style parameter, internal pipeline selection); trusty-mpm/GUI (style selector, downstream) |
| DOC-63 | `SPEC-OKGSRC-01~draft` … `-14~draft` | [OKG Sources: Per-Assistant Knowledge Sources, Scheduled Refresh, and the Untrusted-Content Boundary](./DOC-63-okg-sources.md) | trusty-agents — assistant home / OKG store, source catalog, scheduled refresh, credential consumption, Knowledge config pane; trusty-kb — `okg` engine; trusty-search — index over the store |
| DOC-64 | `SPEC-CREDPANEL-01~draft` … `-09~draft` | [The Credentials Panel: Per-Assistant Credential Sets, Transfer, and the User-Granted Copy](./DOC-64-credentials-panel.md) | trusty-agents — the assistant configuration surface (panel, backing route, audited actions); trusty-common — the authority it is a **client** of (`Principal`, `CredentialRef`, grants, revocation state, audit stream). Encodes the owner's 2026-08-03 #4040 answers (one store per instance; assistant asks, only the user grants; one audit stream at per-call grain) and finds that DOC-45 §9.1's landed record shape **requires amendment** to carry the panel's events (§10.3) |
| DOC-65 | `SPEC-UNIVAGENT-01~draft` … `-06~draft` | [Universal Framework Agents: Catalog, Boundaries, and the Four-Category Model](./DOC-65-universal-framework-agents.md) | trusty-mpm — bundled agent catalog, delegation roster, language scoping; consumed identically by trusty-code and referenced by trusty-agents' sub-agent tier. Catalogs the universal (non-language-gated) agent roster, maps it onto ADR-0025's four-category model, and reports (not resolves) the deprecated-but-still-deployed `ops` agent, the unscoped platform-ops agents (`gcp-ops`/`vercel-ops`), and undocumented routing gaps |
| DOC-66 | `SPEC-SESSWS-01~draft` … `-07~draft` | [Session and Workstream in trusty-mpm: the 1:N model, lifecycle, and slot semantics](./DOC-66-session-workstream-model.md) | trusty-mpm — session/workstream data model, launch and provisioning paths, worktree reclamation. Encodes [ADR-0030](../adr/0030-sessions-own-many-workstreams-from-the-tm-checkout.md): one session owns many workstreams, the session's home is the tm checkout (managed, shared with the user — not the user's own clone), refreshed non-destructively, and the ~5 workstream cap is an advisory attention limit. Re-scopes DOC-52 §1.5/§3.1 |
| DOC-67 | `SPEC-TGAUDIT-01~draft` … `-13~draft` | [tga AUDIT Mode: Remote Codebase Analysis for Acquisition Due Diligence](./DOC-67-tga-audit-mode.md) | `trusty-git-analytics` (tga) — orchestration, new `audit` subcommand, DD-manifest adapter; `trusty-review` — existing DD report pipeline, consumed unmodified; `trusty-analyze` — existing HTTP analysis surface, consumed unmodified by trusty-review, not touched by tga |
| DOC-68 | `SPEC-AUDITPKG-01~draft` … `-15~draft` | [The Audit Engagement Handoff Package: Select, Clone, Analyze, Sign](./DOC-68-audit-handoff-package.md) | `trusty-audit` — the auditor client (orchestration, working directory, engagement config, tool seam); `trusty-git-analytics` (tga) — clone acquisition, the audit sweep, manifest emission; `trusty-installer` — pinned binary download and verification; `trusty-review` — report rendering, invoked unmodified as a subprocess |
| DOC-69 | `SPEC-DECLSEARCH-01~draft` … `-09~draft` | [Client-Declared Search Modes: Un-Fused Lanes, Paging, and the Cosine Sort](./DOC-69-client-declared-search-modes.md) | `trusty-search` — search entry point, lane selection, HTTP/MCP search surfaces, result envelope; consumed by `trusty-review`, `trusty-code`, and the trusty-search Svelte UI. Implements [ADR-0046](../adr/0046-client-declared-search-modes-replace-the-fused-score.md): the client declares the mode, RRF fusion is removed, BM25 and KG return as separate labelled sets, cosine is a sort and never a published score. Replaces the calibrated-confidence ask in #4976, which the owner rejected |
| DOC-70 | `SPEC-BOARDAXIS-01~draft` … `-14~draft` | [Linear Project-Board Selection as a Second Audit Selection Axis](./DOC-70-linear-board-selection-axis.md) | `trusty-audit` — pre-sweep board selection, the `state/` record, the Linear credential's lifetime; `trusty-common` — the one Linear client the audit path consumes, extended with two workspace-scoped calls; `trusty-git-analytics` (tga) — the board-listing subcommand, the pinned work-item corpus, the commit partition; `trusty-review` — the report section that makes the axis visible. Adds a second selection axis DOC-68 §6's `gh`-only repo flow does not anticipate: a board scopes the work-item corpus and the commit partition, never the repository set and never the time window. Hard-depends on #5219 (write side) and #5405 (read side) |
| DOC-71 | `SPEC-AUDITTPL-01~draft` … `-08~draft` | [Audit Dimensions and Templates](./DOC-71-audit-dimensions-and-templates.md) | `trusty-audit` — dimension query tables and the engagement manifest; `trusty-review` — report narrative templates and section instructions; `trusty-git-analytics` (tga) — agentic-commit detection and authorship data consumed by two of the new dimensions. Distills established technical-DD practice into a 16(+1)-dimension checklist, grounds a gap assessment against the current six-dimension evidence chain, and specifies a two-half template model (markdown narrative + Rust dimension-query table) that extends `DD_DIMENSIONS` without moving the query-intelligence-lives-in-trusty-audit ruling |
| DOC-72 | `SPEC-ANALYZELSP-01~draft` … `-12~draft` | [trusty-analyze On-Demand Language-Server Capability](./DOC-72-analyze-on-demand-language-server.md) | `trusty-analyze` — the language-server supervisor, the versioned result store, and the new `analyze.lsp_*` socket/MCP methods; `trusty-common` — the on-demand entry point (`uds::OnDemandAnalyze`, #6350); `trusty-mpm` — the new bundled `analyze` skill; `trusty-agents-common` — the `BASE-ENGINEER.md` tool-use instructions; `trusty-review` — the audit path's only client of trusty-analyze. Records the owner ruling of 2026-09-01 on #6589 (the Claude Code LSP plugin is not enabled by default; the capability moves into analyze and is used judiciously) and the scope expansion that makes the tools part of the analyze skill, the base coding agent's instructions, and the audit toolkit. The batch checkers stay the merge-chain gate; navigation stays on the `trusty-search` AST index |
| DOC-73 | `SPEC-UNIDASH-01~draft` … `-17~draft` | [The Unified mpm/code/agents Dashboard: One Event Stream, List and Tree](./DOC-73-unified-mpm-code-agents-dashboard.md) | `trusty-events` — the event bus, its own launchd-supervised daemon ([ADR-0065](../adr/0065-trusty-events-process-placement.md), 2026-10-02; it was console-hosted before); `trusty-console` — the two stream routes, the object viewer, the bus reader (an `events.subscribe` client of `trusty-events`), console's first SSE surface, and (§§12-17) the console-hosted dashboards for search/memory/analyze/mpm and the new Disk view; `trusty-common` — the `control_bus` wire contract and the shared `PushClient`; `trusty-agents-common` — the `HarnessEvent` envelope, extended with `id` and `parent_id` and a new `Action` payload arm; `trusty-mpm`, `trusty-code`, `trusty-agents` — the three event sources and their adapters; `trusty-search`, `trusty-memory` — new `PushClient` producers for the activity-pulse addendum (§15). Records that ADR-0005's envelope still has zero producers and zero consumers, specifies the typed `ActionEvent` taxonomy the directive of 2026-09-02 asks for, and generalizes [DOC-72](https://github.com/bobmatnyc/trusty-tools/pull/6607) §4's console relay from one daemon to three. DOC-72 remains in open PR #6607 and is not yet a file on `main`. §§12-17 (added 2026-09-06) codify the owner's console-displays/dashboard-manages ruling, the row-click contract, activity pulses, and the Disk dashboard. Tracking issue [#6611](https://github.com/bobmatnyc/trusty-tools/issues/6611); the §§12-17 amendment tracks on epic [#6922](https://github.com/bobmatnyc/trusty-tools/issues/6922) |
| DOC-74 | `SPEC-SECRETS-01~draft` … `-15~draft` | [Secrets Integration: External Vaults (1Password, Keeper) and the OS Keychain Behind `tm secrets`](./DOC-74-secrets-integration.md) | `trusty-secrets` — the `SecretBackend` trait, project and owner scopes, masking, lazy resolution and exec grants; `trusty-mpm` — the tm daemon and `tm secrets` CLI group as clients of the trusty-secrets socket that serves the `secrets.*` methods (owner ruling 24, 2026-10-02), and the reference-only MCP tools; `trusty-console` — the `secrets_uds` bridge and `/tools/secrets/` page; `trusty-common` — the shared CLI-runner and UDS seams; `trusty-agents`, `trusty-code` — consumers. Amended 2026-10-01 and 2026-10-02 for the console secrets service ([PRD-SECRETS-01](../prd/PRD-SECRETS-01-console-secrets.md)). Amended 2026-10-24 (owner ruling D3b, #10237): §15.11 typed secrets and test adapters, [ADR-0072](../adr/0072-probes-run-inside-the-secrets-server-and-a-type-is-index-metadata.md). Extends [DOC-45](./DOC-45-credential-authority-model.md)'s at-rest storage tier (§11) with project-scoped, multi-backend, externally-managed vaults; does not renegotiate DOC-45's principal/grant/audit model |
| DOC-75 | `SPEC-TCMVP-01~draft` … `-06~draft` | [trusty-code v0.7.0 · Claude Code TUI Parity + PM-Delegated Coding Tasks](./DOC-75-tcode-tui-mvp-parity.md) | `trusty-code` — `tcode tui`, `trusty-code-tui` shared REPL crate, `tui_client::engine`, `task::executor` tool registry. Spec of record for milestone [87](https://github.com/bobmatnyc/trusty-tools/milestone/87); narrows epic [#7939](https://github.com/bobmatnyc/trusty-tools/issues/7939) to two tracks over [DOC-50](./DOC-50-tcode-tui-claude-code-clone.md) §4: the solo-agent-default cut, and (owner ruling 2026-09-19) a PM-delegated coding-task cut |
| DOC-76 | `SPEC-TCPARITY-01~draft` … `-06~draft` | [tcode TUI parity map: zones, messages, interaction, instruction adherence](./DOC-76-tcode-tui-parity-map.md) | `trusty-code` — `tcode tui`, `trusty-code-tui` shared REPL crate, `tui_client::engine`, `task::executor` tool registry; comparison baseline is `trusty-mpm`'s instruction-assembly and delegation stack. The researched, file:line-cited parity map behind [DOC-75](./DOC-75-tcode-tui-mvp-parity.md)'s milestone-87 cut: functional zones, the trusty-mpm instruction-adherence baseline, message handling, the interaction model, a gaps table, and the test surface. Records the owner ruling that #8182's scope is statusline + subagent panel + `/tasks` + shift-tab cycle, and the retargeting of [#8208](https://github.com/bobmatnyc/trusty-tools/issues/8208)/[#8209](https://github.com/bobmatnyc/trusty-tools/issues/8209) to `trusty-agents` |
| DOC-77 | `SPEC-TELEM-01~draft` … `-16~draft` | [Runtime-Switchable Telemetry for Trusty Daemons](./DOC-77-runtime-switchable-telemetry.md) | new workspace crate `trusty-telemetry` (unpublished) — always-compiled lightweight core, MCP tool triplet (`telemetry_set`/`telemetry_status`/`telemetry_summary`) beside each daemon's `console_metrics`, on the existing UDS same-UID surface; first consumer `trusty-search`. Records the owner rulings of 2026-09-19 on epic [#8295](https://github.com/bobmatnyc/trusty-tools/issues/8295): a Cargo feature is never the on/off switch, telemetry never persists across a restart, and heavy tools (`console-subscriber`, `dhat`, `pprof-rs`, and a `samply` trial) stay feature-gated and rebuild-only. Phase 1 is [#8296](https://github.com/bobmatnyc/trusty-tools/issues/8296). §§11-16 (added 2026-09-19) specify phase 2's per-session/per-agent telemetry attribution across the harness daemons (`trusty-mpm`, `trusty-code`, `trusty-agents`), the console AGGREGATE / crate-dashboard DETAIL views, and the data contract [#8298](https://github.com/bobmatnyc/trusty-tools/issues/8298)'s load-based admission rule reads |
| DOC-78 | `SPEC-MODS-01~draft` … `-06~draft` | [Claude Code Mods in trusty-mpm: Observation, Interface, and Guard Hardening](./DOC-78-claude-code-mods-integration.md) | `trusty-mpm` — launch settings, `tm hook`, daemon ingest, `content/`; `trusty-console` — event bus consumer. Proposed post-2.0.0 design (owner direction 2026-10-02) for using Claude Code 2.1.287 mods to observe sessions, show build slots and architect messages in-session, and add a fail-closed layer beside pm-guard; includes the mod-as-bypass and fail-open analysis |
| DOC-79 | `SPEC-MEMSYNC-REQ-01~draft` … `-15~draft` | [Shared Engineering-Project Memory Sync: Requirements](./DOC-79-memory-sync-requirements.md) | `trusty-memory` — sync connector, dream worker and local ingest boundary; `trusty-common` — `memory_core` record model and dream passes. Requirements for syncing engineering-project memory across users and machines (owner rulings and decisions 2026-10-04): sync-only connector, recall always local, project identity mandatory (committed UUID plus explicit bind), memory never duplicates tickets/specs/requirements or their status, every record carries decision state and canonical-artifact links, fail-closed failure rules, and the dream cycle moved into a daemon-supervised child; conformance cases C-01 to C-69 with a traceability table |
| DOC-80 | `SPEC-MEMSYNC-01~draft` … `-11~draft` | [Shared Engineering-Project Memory Sync: Design, API Proposal and Plan](./DOC-80-memory-sync-design.md) | `trusty-memory` — connector and dream worker child processes, sync and dream RPCs, status; `trusty-common` — record fields and dream decide/apply split (runtime owner assigned by the Architect); remote memory-store API and wire-types crate. Verified baseline, one supervision model for both children, closed record envelope, consistency model and fail-closed rules, HTTP API proposal, auth options with GitHub evaluated, dream worker design, ownership boundary, decisions (OQ-1 to OQ-4) and open questions, staged plan and unfiled issue breakdown. Decisions: [ADR-0068](../adr/0068-memory-sync-and-dream-run-as-daemon-supervised-child-processes.md), [ADR-0069](../adr/0069-remote-memory-store-api-spec-location.md), [ADR-0070](../adr/0070-memory-store-reference-implementation-repository.md) (all Proposed) |
| DOC-81 | `SPEC-RUNTIMES-01~draft` … `-06~draft` | [Multi-Runtime Launcher: Runtime Adapter Bundle for Codex, OpenCode and Gemini CLI](./DOC-81-multi-runtime-launcher.md) | `trusty-mpm` — `runtime/` adapter bundle, launch, resume, pane cues, `--runtime` surface. Extends `RuntimeAdapter`/`RuntimeKind`; maps every Claude Code control the launcher uses to an adapter operation; per-runtime gaps and degradations for Codex, OpenCode and Gemini CLI (UNCONFIRMED markers carried); migration order, test strategy and sub-issue breakdown. Product requirements: [PRD-RUNTIMES-01](../prd/PRD-RUNTIMES-01-multi-runtime-launcher.md). Cursor stays on epic [#7342](https://github.com/bobmatnyc/trusty-tools/issues/7342) |
| DOC-82 | `SPEC-LEDGER-01~draft` … `-09~draft` | [Portfolio Intent Ledger and Dashboard: Data Contract, Session Reporting and Architect Aggregation](./DOC-82-portfolio-intent-ledger-dashboard.md) | `trusty-architect` — shared Ledger and dashboard data layer; `trusty-mpm` — `tm dbatg`, `tm architect dashboard`, init and doctor; `trusty-console` — dashboard route. One implementation for PM and Architect sessions: collections, ids, record rules, storage and access, session reporting, Architect aggregation, migration of prototype copies, 16 schema/code gaps, IL-talk (il blocks, R reply library, agent read rules, MCP use; §9). Owner ruling 2026-10-19 recorded as DECIDED. Issues A-G: #10062 to #10068 |
| DOC-83 | `SPEC-ARCHITECT-01~draft` … `-07~draft` | [The Architect: identity, voice, duties and the 2.0 build](./DOC-83-architect-identity-voice-duties.md) | `trusty-mpm` — Architect launch and seed, shipped manual `content/instructions/architect/architect.md`; `trusty-architect` — launcher crate. Moved from the Architect project under [#9291](https://github.com/bobmatnyc/trusty-tools/issues/9291). Requirements and rulings R1-R9 (owner rulings 2026-09-28 to 2026-10-11): rename, voice, local-only data, duties, the two-way Codex voice relay, and the dashboard Briefs section with its Markdown reader. `SPEC-ARCHITECT-01` is the id used before the move and stays valid as the alias |
| DOC-84 | `SPEC-SUPERVISOR-01~draft` … `-08~draft` | [Fleet supervisor: design and decisions](./DOC-84-fleet-supervisor-design-and-decisions.md) | `trusty-mpm` — Architect question collector and event log (prototype; native build in #8436). Moved from the Architect project under [#9291](https://github.com/bobmatnyc/trusty-tools/issues/9291). **Superseded in part by [DOC-83](./DOC-83-architect-identity-voice-duties.md)**; remains the design of record for question collection, the append-only question event log, asking the user, and monitoring; decisions D1-D11 (2026-09-24). `SPEC-SUPERVISOR-01` is the id used before the move and stays valid as the alias |
| DOC-85 | `SPEC-CHMODE-01~draft` … `-07~draft` | [Channel modes: bot / service account and personal](./DOC-85-channel-modes-bot-and-personal.md) | `trusty-channels` — route policy, host ceiling, audit; `trusty-common` — credential registry. Two modes for every channel (Notion, Slack, Google Chat, Google Docs, Telegram): allow/deny table, per-use routes, `bot_ref` / `personal_ref` binding, per-channel credential table, Notion worked example. Amends the #8454 2026-09-23 ruling (Dd7) |
| DOC-86 | none yet (design draft; no `SPEC-` IDs declared) | [#10459 — one main-thread ticket for Architect set/copy and 1-step direct commands](./DOC-86-main-thread-ticket-design.md) | `trusty-mpm` (Architect session only) — main-thread ticket, turn grants, `/tm-run`; `trusty-secrets` — provenance; `trusty-common` — credential path. Design draft, no code |
| DOC-87 | `SPEC-OWNERCON-01~draft` … `-08~draft` | [Typed owner constraints](./DOC-87-typed-owner-constraints.md) | `trusty-architect` ledger, Architect relay, PM dispatch, `trusty-mpm` pm-guard — shared owner-provenance guardrails: typed owner constraints, enforcement points, lifecycle. Follow-up to [#10780](https://github.com/bobmatnyc/trusty-tools/issues/10780) |
| DOC-88 | `SPEC-FIXBAR-01~draft` … `-08~draft` | [Fix bar: acceptance-criterion class](./DOC-88-fix-bar-acceptance-criterion-class.md) | Completion Standard (framework core, Architect core, `tm-workflow`, `architect-completion-standard`), `code-review-standards` rubric, prompt goldens. A finding of any severity that fails a stated acceptance criterion blocks; [#10803](https://github.com/bobmatnyc/trusty-tools/issues/10803) |
| DOC-89 | `SPEC-OKF-01~draft` | [trusty-okf: building and maintaining OKF bundles](./SPEC-OKF-01.md) | `trusty-okf` (new) — OKF bundle build, validation, migration, import and the `search-feed` index-feed loop; `trusty-agents` — agent glue, binding, index creation; `trusty-search` — index identity and path admission (D1, D2). Accepted r7.1 2026-11-03 (owner); design only, no code. Filed under [#10743](https://github.com/bobmatnyc/trusty-tools/issues/10743) with [ADR-0075](../adr/0075-trusty-okf-consolidates-trusty-kb-and-owns-the-index-feed-loop.md) |
| DOC-90 | `SPEC-SLEDNET-01~draft` … `-11~draft` | [Cloud sled network boundary](./DOC-90-cloud-sled-network-boundary.md) | sled image, `trusty-console` (inbound, token), `trusty-agents` (`tagent --api`), update checks, egress proxy — console is the one inbound surface, one allowlisted egress proxy the one outbound surface. Owner ruling D1b 2026-11-11; [#11054](https://github.com/bobmatnyc/trusty-tools/issues/11054) |
| DOC-91 | `SPEC-TECHLEVEL-01~draft` … `-08~draft` | [Settable technical level for Architect owner-facing text](./DOC-91-architect-technical-level.md) | `python/trusty-architect` — level reader, hook line, settings selector, level lint; Architect manual and skills under `content/instructions/architect/`; `trusty-architect` dashboard store. Six levels (non-technical to cto), default `pm`, per-item detail on request, per-user level for secondary users; relays and records stay technical. Owner ruling 2026-11-11; [#11064](https://github.com/bobmatnyc/trusty-tools/issues/11064) |
| DOC-92 | `SPEC-ILCHAN-01~approved` … `-11~approved`, `SPEC-ILCHAN-12~draft` | [Intent Ledger as the PM-agent channel, for every harness](./DOC-92-il-pm-agent-channel.md) | `trusty-mpm` — `tm hook`, daemon ledger methods, `tm dbatg`, runtime adapters; `trusty-code` — `delegate_to_agent`, search and memory clients; `trusty-architect` — dbatg ledger; generated Codex and tcode instructions. Tracked under #11819 |
| DOC-93 | `SPEC-REVSKILL-01~draft` … `-11~draft` | [trusty-review repo-named review skills](./DOC-93-trusty-review-repo-skills.md) | `trusty-review` — `[[review.skills]]` in `.trusty-review.toml`, `.claude/skills/<name>/SKILL.md` read at the pull request base commit, size caps, skip reporting, prompt block, review record, CLI, local MCP and webhook surfaces. Tracked under [#11899](https://github.com/bobmatnyc/trusty-tools/issues/11899) |
| DOC-94 | `SPEC-ASSTACC-01~draft` … `-06~draft` | [Trusty Assistants release acceptance](./DOC-94-assistants-release-acceptance.md) | `trusty-assistants` (`ta`) — R1-R12, milestones M1-M3, per-milestone acceptance criteria, evidence rule, open decisions. Tracked under [#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453) |
| DOC-95 | `SPEC-LOGSVC-01~draft` … `-13~draft` | [Log management service](./DOC-95-log-management-service.md) | trusty-common (`log_retention`) and trusty-mpm (`tm logs sweep`, launchd job `com.trusty.logs.sweep`) — one retention service for every trusty log file under `~/`: inventory, hard requirements, retention parameters, copytruncate for launchd-held files, rollout phases. |
| DOC-96 | `SPEC-NAMEONLY-01~draft` … `-08~draft` | [trusty-search name-only entries for online-only files](./DOC-96-trusty-search-name-only-entries.md) | `trusty-search` — name-only index entries for cloud-evicted files, the online-only result marker, on-demand download, eviction lifecycle, prune WARN fix. Tracked under [#13428](https://github.com/bobmatnyc/trusty-tools/issues/13428) |
| DOC-97 | `SPEC-BROWSEOBS-01~draft` … `-10~draft` | [Trusty Browser read-only observe capabilities](./DOC-97-trusty-browser-observe-capabilities.md) | `trusty-browser` — rendering timing observer (`page_timing`), click-path explorer, API crawler: one typed contract for the broker op and the MCP tool, read-only guarantees, redaction, budget, trace id. Observer first; explorer and crawler are later phases. Tracked under [#13486](https://github.com/bobmatnyc/trusty-tools/issues/13486), [#13487](https://github.com/bobmatnyc/trusty-tools/issues/13487), [#13488](https://github.com/bobmatnyc/trusty-tools/issues/13488) |
| DOC-98 | `SPEC-TESTTIERS-01~draft` | [Tiered testing](./DOC-98-tiered-testing.md) | test gates — three tiers, required checks, result reuse on gate rows, what each GitHub event runs, release run, miss log. Tracked under [#14170](https://github.com/bobmatnyc/trusty-tools/issues/14170) |

> **Related catalog — Trusty Code implementation status.** [Trusty Code
> specification and ADR reconciliation](../trusty-code/spec-adr-reconciliation.md)
> outranks DOC-39, DOC-48, DOC-50, DOC-51, DOC-60, DOC-61, DOC-62, and DOC-65
> on whether trusty-code's behavior ships, is partial, deferred, or
> superseded (#5433). It complements those specs' behavioral detail; it does
> not replace it.

> **Catalog note — `DOC-73` claim.** `DOC-72` is claimed by open pull request
> [#6607](https://github.com/bobmatnyc/trusty-tools/pull/6607) on branch
> `docs/6606-analyze-lsp-spec`, which the note below could not have seen when it
> named `DOC-72` as next free. **Next free `DOC-N` = `DOC-99`** (updated
> 2026-12-24 — `DOC-98` claimed by
> [Tiered testing](./DOC-98-tiered-testing.md) under #14170.
> Prior note: 2026-12-13 — `DOC-97` claimed by
> [Trusty Browser read-only observe capabilities](./DOC-97-trusty-browser-observe-capabilities.md) under #13486.
> Prior note: 2026-12-12 — `DOC-96` claimed by
> [trusty-search name-only entries](./DOC-96-trusty-search-name-only-entries.md) under #13428.
> Prior note: 2026-12-04 — `DOC-95` claimed by
> [Log management service](./DOC-95-log-management-service.md).
> Prior note: 2026-12-02 — `DOC-94` claimed by
> [Trusty Assistants release acceptance](./DOC-94-assistants-release-acceptance.md) under #12453.
> Prior note: 2026-11-26 — `DOC-93` claimed by
> [trusty-review repo-named review skills](./DOC-93-trusty-review-repo-skills.md) under #11899.
> Prior note: 2026-11-25 — `DOC-92` claimed by
> [Intent Ledger as the PM-agent channel](./DOC-92-il-pm-agent-channel.md) under #11819.
> Prior note: 2026-11-12 — `DOC-91` claimed by
> [Settable technical level for Architect owner-facing text](./DOC-91-architect-technical-level.md) under #11064.
> Prior note: 2026-11-11 — `DOC-90` claimed by
> [Cloud sled network boundary](./DOC-90-cloud-sled-network-boundary.md) under #11054.
> Prior note: 2026-11-08 — `DOC-89` claimed by
> [SPEC-OKF-01 trusty-okf](./SPEC-OKF-01.md) under #10743.
> Prior note: 2026-11-08 — `DOC-87` and `DOC-88` claimed by
> [Typed owner constraints](./DOC-87-typed-owner-constraints.md) and
> [Fix bar: acceptance-criterion class](./DOC-88-fix-bar-acceptance-criterion-class.md).
> Prior note: 2026-10-29 — `DOC-86` claimed by
> [#10459 main-thread ticket design](./DOC-86-main-thread-ticket-design.md).
> Prior note: 2026-10-27 — `DOC-85` claimed by
> [Channel modes](./DOC-85-channel-modes-bot-and-personal.md).
> Prior note, retained for history: 2026-10-24 — `DOC-83` and `DOC-84` claimed by
> [The Architect](./DOC-83-architect-identity-voice-duties.md) and
> [Fleet supervisor: design and decisions](./DOC-84-fleet-supervisor-design-and-decisions.md)
> ([#9291](https://github.com/bobmatnyc/trusty-tools/issues/9291)).
> Prior note, retained for history: 2026-10-19 — `DOC-82` claimed by
> [Portfolio Intent Ledger and Dashboard](./DOC-82-portfolio-intent-ledger-dashboard.md).
> Prior note, retained for history: 2026-10-05 — `DOC-81` claimed by
> [Multi-Runtime Launcher](./DOC-81-multi-runtime-launcher.md); `DOC-79` and `DOC-80`
> are claimed by open PR [#9176](https://github.com/bobmatnyc/trusty-tools/pull/9176).
> Prior note, retained for history: 2026-10-02 — `DOC-78` claimed by
> [Claude Code Mods in trusty-mpm](./DOC-78-claude-code-mods-integration.md).
> Prior note, retained for history: 2026-09-19 — `DOC-77` claimed by
> [Runtime-Switchable Telemetry for Trusty Daemons](./DOC-77-runtime-switchable-telemetry.md),
> verified free on `origin/main` per that document's own DOC-N claim line).
> Prior note, retained for history: 2026-09-16 — `DOC-76` claimed by
> [tcode TUI parity map: zones, messages, interaction, instruction adherence](./DOC-76-tcode-tui-parity-map.md),
> verified free on `origin/main` per that document's own DOC-N claim line).
> Prior note, retained for history: 2026-09-16 — `DOC-75` claimed by
> [trusty-code TUI MVP: Claude Code Interactive-Loop Parity](./DOC-75-tcode-tui-mvp-parity.md),
> verified free on `origin/main` per that document's own DOC-N claim line.
> Before that — 2026-09-11 — `DOC-74` claimed by
> [Secrets Integration](./DOC-74-secrets-integration.md), verified free on
> `origin/main` per that document's own DOC-N claim line. Before that —
> 2026-09-02 — `DOC-73` claimed by
> [The Unified mpm/code/agents Dashboard](./DOC-73-unified-mpm-code-agents-dashboard.md),
> verified free on `origin/main` (`734b61e13`) and on
> `origin/docs/6606-analyze-lsp-spec`: no filename or self-label claim under
> `docs/specs/**` on either branch beyond this catalog note, no open pull request
> claiming `DOC-73`, `scripts/check_doc_numbers.sh` clean (132 docs / 126 claims,
> 3 grandfathered, 0 violations) before the file was added.

> **Catalog note — `DOC-34` gap.** `DOC-34` (`SPEC-CFGDIR-01~draft`…`-05~draft`,
> [Managed sessions launch with a tm-owned `CLAUDE_CONFIG_DIR`](./managed-session-config-dir.md))
> was assigned (#1999) but not yet added as a catalog row; noted here rather than fixed in this
> PR to keep this change scoped to DOC-35.

> **Catalog note — `DOC-28` self-label collision (uncataloged spec).** The file
> [`mpm-cutover-resume-native-optimization.md`](./mpm-cutover-resume-native-optimization.md)
> self-labels its header as **`DOC-28`**, which collides with the canonical DOC-28
> ([trusty-mpm Self-Awareness](./trusty-mpm-self-awareness.md), the entry above). That
> file is **not** in this catalog. The collision is flagged here rather than resolved by
> renumbering the file in-place (its self-label and any inbound references are left
> untouched); a follow-up should assign it the next free `DOC-N` and add a catalog row.
> **Next free `DOC-N` = `DOC-73`** (updated 2026-09-01 — DOC-72 claimed by
> [trusty-analyze On-Demand Language-Server Capability](./DOC-72-analyze-on-demand-language-server.md),
> verified free on `origin/main` (`22e0cc74d`): the only `DOC-72` mention
> anywhere in the tree was this catalog note itself, no open pull request claims
> a `DOC-N` (one PR open, unrelated), and `scripts/check_doc_numbers.sh` was
> clean (132 docs / 126 claims, 3 grandfathered, 0 violations) before the file
> was added.
>
> Previously — updated 2026-08-21 — DOC-71 claimed by
> [Audit Dimensions and Templates](./DOC-71-audit-dimensions-and-templates.md),
> verified free on `origin/main` (`973cce38`): no filename or self-label claim
> under `docs/specs/**` beyond this catalog note, no open pull request claiming
> `DOC-71`/`DOC-72`, `scripts/check_doc_numbers.sh` clean (0 violations) before
> the file was added.
>
> Previously — updated 2026-08-13 — DOC-70 claimed by
> [Linear Project-Board Selection as a Second Audit Selection Axis](./DOC-70-linear-board-selection-axis.md),
> verified free on `origin/main` (`e892334f`): no filename or self-label claim
> under `docs/specs/**` beyond this catalog note and DOC-69's reference to it,
> no open pull request claiming `DOC-70`/`DOC-71`, `check_doc_numbers.sh` clean
> (120 docs / 114 claims, 3 grandfathered, 0 violations) before the file was
> added.
>
> Before that — updated 2026-08-12 — DOC-69 claimed by
> [Client-Declared Search Modes: Un-Fused Lanes, Paging, and the Cosine Sort](./DOC-69-client-declared-search-modes.md),
> verified free on `origin/main` (`c40d8f3ce`): no filename or self-label claim
> under `docs/specs/**`, no open pull request claiming `DOC-69`/`DOC-70`,
> `check_doc_numbers.sh` clean (118 docs / 112 claims, 3 grandfathered, 0
> violations) before the file was added.
>
> Previously — updated 2026-08-11 — DOC-68 claimed by
> [The Audit Engagement Handoff Package: Select, Clone, Analyze, Sign](./DOC-68-audit-handoff-package.md),
> verified free on `origin/main` (`aadbbd5bb`): no filename or self-label claim
> under `docs/specs/**`, no open pull request claiming `DOC-68`/`DOC-69`,
> `check_doc_numbers.sh` clean (116 docs / 110 claims, 3 grandfathered, 0
> violations) before the file was added.
>
> Previously — updated 2026-08-08 — DOC-67 claimed by
> [tga AUDIT Mode: Remote Codebase Analysis for Acquisition Due Diligence](./DOC-67-tga-audit-mode.md),
> verified free on `origin/main` (`70d795a7`): no filename or self-label claim
> under `docs/specs/**`, no open pull request claiming a `DOC-N`,
> `check_doc_numbers.sh` clean (106 docs / 100 claims, 4 grandfathered, 0
> violations) before the file was added.
> Previously — updated 2026-08-05 — DOC-66 claimed by
> [Session and Workstream in trusty-mpm](./DOC-66-session-workstream-model.md),
> verified free on `origin/main` (`184bc0d8`): no filename or self-label claim
> under `docs/specs/**`, no open pull request claiming a `DOC-N`,
> `check_doc_numbers.sh` clean (100 docs / 94 claims) before the file was added.
> Previously — updated 2026-08-04 — DOC-65 claimed by
> [Universal Framework Agents](./DOC-65-universal-framework-agents.md) (#4755),
> verified free on `origin/main` (`d6e13326`): no filename/self-label claim
> under `docs/specs/**`, no open pull requests at all, `check_doc_numbers.sh`
> clean (96 docs / 90 claims) before the file was added. Previously — updated
> 2026-08-03 — DOC-64 claimed by
> [The Credentials Panel](./DOC-64-credentials-panel.md) (#4663), verified free four
> ways per the scan-before-claim rule: no filename claim or header self-label under
> `docs/specs/**` or `docs/trusty-installer/research/02-design/**` on `origin/main`
> (`99f085a3`); no claim in any **OPEN** pull request (#4526, #4578, #4640, #4641 —
> none a spec), the check `scripts/check_doc_numbers.sh` structurally cannot make;
> no claim on any remote branch, the only unmerged numbered spec being
> `spec-twin-lead-architecture`'s `DOC-44`; and `check_doc_numbers.sh` clean at
> 95 docs / 89 claims. Previously — updated 2026-08-01 — DOC-63 claimed by
> [OKG Sources](./DOC-63-okg-sources.md), and DOC-62 by the concurrently-authored
> Style Modes for Coding Delegation spec (PR #4529) — the two claimed DOC-62
> simultaneously and OKG Sources renumbered; DOC-60 claimed by
> [Unified Agent Communication](./DOC-60-bus-based-agent-messaging.md) (retitled from
> "Bus-Based Agent Messaging" in its Rev 1 update to reflect its now-unified
> user↔assistant / assistant↔sub-agent / assistant↔assistant scope; filename
> unchanged) and DOC-61 by
> [Canonical Agent Standard](./DOC-61-canonical-agent-standard.md); DOC-59 claimed by
> [P1/P2 Instruction Restructure](./SPEC-PMINSTR-01-p1-p2-instruction-restructure.md),
> DOC-58 claimed by
> [Knowledge Section Addendum: K-d Attached Search Indexes](./DOC-58-knowledge-kd-attached-indexes.md),
> DOC-55 claimed by
> [Universal OKG Importer](./okg-universal-importer.md), DOC-56 by
> [Agent Configuration Sync](./trusty-agents-agents-sync.md), and DOC-57 by
> [Five-Section Agent Configuration](./agent-config-five-sections.md)):
> the highest cataloged number is now **DOC-62**; before it, **DOC-59** claimed the next free number after
> **DOC-58**, itself claimed after
> **DOC-54** ([Trusty Agents Product Specification](./trusty-agents-product-spec.md))
> per the scan-before-claim rule ([DOC-38 §4.1](./spec-linked-documentation.md) — a catalog's "next free"
> note is a *hint, not authority*; the scan is authoritative). DOC-44/45 are claimed by the
> unmerged `spec-twin-lead-architecture` branch ([DOC-44 Engineering Lead Twin Orchestration](https://github.com/bobmatnyc/trusty-tools/tree/spec-twin-lead-architecture));
> DOC-34 is assigned ([`managed-session-config-dir.md`](./managed-session-config-dir.md),
> #1999 — still a catalog gap), DOC-35/36/38/39/40/41/46/47/48/50/51/52/53/54/55/56/57/58 are cataloged (DOC-49 was pre-claimed by PR #3313), and **DOC-37** is
> self-labeled by [`trusty-search-managed-repo-awareness.md`](./trusty-search-managed-repo-awareness.md)
> (`SPEC-SEARCHREPO-01~draft`…, uncataloged). What was open PR #2792 (Eve-style agent framework
> for trusty-agents) previously also self-labeled `DOC-37` for this unrelated spec — that
> collision is now resolved: PR #2792 renumbered to **DOC-41** per the
> scan-before-claim check, and `DOC-37` remains solely claimed by
> `trusty-search-managed-repo-awareness.md`. The DOC-N assignment rule (scan-before-claim)
> and collision handling are now normative in [DOC-38 §4.1](./spec-linked-documentation.md#SPEC-SLD-01~draft)
> (note: `{#SPEC-…}` cross-links are best-effort on github.com — GitHub does not
> honor explicit heading IDs, DOC-38 §4.3 — so this link lands on the file; scan
> for §4.1 from there).

> **Catalog note — `DOC-45` claimed, and a correction to the note above.** The
> note above states that *"DOC-44/45 are claimed by the unmerged
> `spec-twin-lead-architecture` branch"*. That is correct for **`DOC-44`** and
> **wrong for `DOC-45`**: the branch carries exactly one numbered spec file
> (`docs/specs/DOC-44-engineering-lead-twin-orchestration.md`, renumbered from
> `DOC-42` on 2026-07-18), and that branch's own catalog note reads *"Next free
> `DOC-N` = `DOC-45`"* — it explicitly does **not** claim 45. The only other
> claimant `DOC-45` ever had was PR **#3039** (*"docs(spec): DOC-45 — Remote MCP
> credential delivery for fleet sessions"*), which is **CLOSED**; its subject
> (#3038) was folded into epic #4040 and is now carried by the `DOC-45` row above
> plus #4568. **`DOC-45` is claimed as of 2026-08-01** by [The Credential
> Authority Model](./DOC-45-credential-authority-model.md) (#4563) — the number
> #4040's own body reserved for this work. Verified free four ways per the
> scan-before-claim rule: no filename claim or header self-label under
> `docs/specs/**` or `docs/trusty-installer/research/02-design/**` on
> `origin/main`; no claim in any **OPEN** pull request — the check
> `scripts/check_doc_numbers.sh` structurally cannot make (its own header says so),
> and the gap that produced the `DOC-62` collision; no claim on the
> `spec-twin-lead-architecture` branch; and no live claimant among closed PRs.
> **`DOC-44` remains claimed by that branch and is still not free.** The next-free
> hint is unchanged at **`DOC-64`** — `DOC-45` is a back-fill of a reserved
> number, not an advance of the high-water mark.

## Status lifecycle

A spec section's **Status** is one of `Draft → Accepted → Superseded`. A `~draft`
revision suffix marks a section that is not yet frozen; the suffix becomes a
version tag (`~v1`, `~v2`, …) when the section is accepted. Draft sections are
where most cross-crate behavior contracts begin — they are linked by code via
SLD even while `~draft` so traceability is established from the first
implementation PR.

## Spec-Linked Documentation (SLD)

**Canonical spec: [DOC-38 — Spec-Linked Documentation](./spec-linked-documentation.md).**
SLD is a **pure, implementation-neutral documentation standard** — usable in any
repository, in any language — by which a **source artifact declares which spec
section governs it**, so a *conforming resolver* (any tool that reads the
declaration) can trace a changed file back to that section. DOC-38 defines the
standard itself: the grammar, not a resolver implementation. As of DOC-38, SLD is
**language-agnostic**: Rust, Python, TypeScript/JavaScript, shell, and TOML/YAML
declare linkage inline via a `# Spec References` comment/docstring block in their
native idiom, using one canonical `(spec-ID, relative-path, anchor)` reference
grammar; **Markdown documents declare linkage canonically in `spec_refs:` YAML
frontmatter** (DOC-38 §2.5, §3.6), with an optional visible section retained for
human readability only.

The Rust form is unchanged — a module-level `//! # Spec References` (or function-level
`/// # Spec References`) rustdoc block linking the spec ID to its anchor:

```rust
//! # Spec References
//!
//! - [`SPEC-CONFORMANCE-03~draft`](docs/specs/intent-conformance.md#SPEC-CONFORMANCE-03~draft)
```

A Markdown document declares the same triple canonically in frontmatter:

```markdown
---
spec_refs:
  - id: SPEC-CONFORMANCE-03~draft
    path: docs/specs/intent-conformance.md
    anchor: SPEC-CONFORMANCE-03~draft
---
```

A conforming resolver is a *reader* of declared links only — it never invents
linkage where none is declared, and it does **not** enforce a four-status
traceability model (an explicit non-goal, DOC-15 §1.3 / DOC-38 §1.3). trusty-common's
`intent_source` (DOC-15 §6) is one *illustrative* resolver, documented as an
informative annex in DOC-38 (Annex A), not as part of the standard itself; extending
it to read SLD references is tracked as a follow-up (DOC-38 §10, F1), not implemented
by this catalog change. See DOC-38 for the normative reference grammar, the
frontmatter schema, and the per-language idioms.

[sld]: #spec-linked-documentation-sld
