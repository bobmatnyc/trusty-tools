# DOC-94 — Trusty Assistants release acceptance

**Status:** Draft
**Subsystem:** trusty-assistants (`ta`) — chat and MCP surfaces, per-assistant turn log, OKG and memory, identity and state, delegation; trusty-console HTTP routes; trusty-code agent loop
**Owner:** owner
**Last-updated:** 2026-12-02
**Spec ID:** `SPEC-ASSTACC-01~draft` … `SPEC-ASSTACC-06~draft` (DOC-94)
**Builds on:** [DOC-38](./spec-linked-documentation.md#SPEC-SLD-01~draft) (spec grammar); [DOC-63](./DOC-63-okg-sources.md) (per-assistant OKG sources).
**Tracker:** [#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)

"MUST" marks a testable requirement. Every acceptance item below is a check that either passes or fails; none is an aspiration.

## 1. Scope {#SPEC-ASSTACC-01~draft}

**ID:** SPEC-ASSTACC-01~draft

This document defines when the assistant core is releasable. The core is the post-#11632 `ta` binary of the `trusty-assistants` crate, running the agent loop from trusty-code. External HTTP goes through trusty-console routes. `ta` binds no network listener.

## 2. Requirements {#SPEC-ASSTACC-02~draft}

**ID:** SPEC-ASSTACC-02~draft

The owner set these requirements on 2026-12-02.

| ID | Requirement |
|---|---|
| R1 | Operation comparable to leading hosted assistants and coding agents. |
| R2 | Automatic, searchable per-assistant OKG and memory, with one primary collection per assistant. |
| R3 | Connectors by any standard, loaded dynamically. |
| R4 | Continuous context with no compression breaks. |
| R5 | Delegation of complex and coding tasks to a trusty-mpm or trusty-code PM. |
| R6 | Provider selection: Bedrock, OpenRouter, Fireworks, Ollama, Lemonade. |
| R7 | Feature and usability comparison against named assistant products, using journeys the owner sets. |
| R8 | Local headless testing. |
| R9 | Stateful chat through an HTTP API and MCP. |
| R10 | Containerized production on a Linux host, cloud later. |
| R11 | Persistent identity and state until a user-confirmed stop. |
| R12 | Self-organizing. Assistants file all content and instructions into a project hierarchy inferred from input, using a project ontology. Working project documents stay separate from the OKG tree and are promoted into OKG sources once stable. Both are indexed automatically. |

## 3. Milestones {#SPEC-ASSTACC-03~draft}

**ID:** SPEC-ASSTACC-03~draft

| Milestone | Theme | Requirements |
|---|---|---|
| M1 | Local headless and stateful chat | R8, R9, R6 |
| M2 | Continuity, memory, identity, delegation, self-organization | R2, R4, R5, R11, R12 |
| M3 | Connectors, write actions with approval, container, comparison | R3, R1, R10, R7 |

## 4. Acceptance criteria {#SPEC-ASSTACC-04~draft}

**ID:** SPEC-ASSTACC-04~draft

### 4.1 M1 — local headless and stateful chat

- **MCP `chat`** (PR #12454). `tools/list` includes `chat`. An MCP turn follows a CLI turn in the same per-instance turn log. After the daemon exits on idle, the next request carries the prior turns. A second assistant never sees the first assistant's turns.
- **Cross-transport recovery.** A fact entered through console HTTP is read by MCP chat, and the reverse, after restarting the console, the MCP client and the daemon. The evidence names the commit, the host, and whether inference was mock or real.
- **Headless script.** One command runs offline against a mock. It covers both surfaces, a restart, and second-assistant isolation. It exits non-zero on any miss. A provider mode runs one real turn.
- **Provider matrix.** For each provider in R6: one real answer, one read-only tool call, and one actionable missing-credential error that names the endpoint.

### 4.2 M2 — continuity, memory, identity, delegation, self-organization

- **Recall beyond the replay window.** With a small replay window, a fact from an early turn reaches the model request through deterministic recall from the turn log. The recalled item carries its turn number and timestamp. A later correction appears after the original and is labelled current. Recall is scoped to the assistant's own log.
- **Auto-ingest.** Chat turns and authorized connector events enter the assistant's OKG and memory with provenance. No duplicates are created. Assistants stay isolated from each other.
- **Durable state.** Identity, goals, commitments and pending delegations survive idle exit, crash and upgrade. Each is recovered exactly once.
- **Confirmed stop.** A stop takes two steps and persists across restart.
- **PM handoff.** A handoff is addressable and supports status, cancel and result. A restart causes no duplicate dispatch.
- **R12 filing and promotion.** Given mixed inputs from two projects, the assistant infers the project for one document and one instruction and files each under that project only. A working document is found by search with no manual index step. After the stabilization rule is met, the document is promoted into OKG sources and the OKG copy is authoritative. Search after promotion returns the OKG source and no stale working copy.

### 4.3 M3 — connectors, write actions, container, comparison

- **Connectors** load on demand by declared capability, with per-assistant credential scope and reconnect. Remote MCP is covered.
- **Write actions** are draft-only and sit behind an approval step.
- **Container.** A pinned image with a persistent volume, backup, restore and rollback.
- **Comparison.** Owner-approved journeys are run and scored on completion, corrections, latency and interaction count.

## 5. Evidence rule {#SPEC-ASSTACC-05~draft}

**ID:** SPEC-ASSTACC-05~draft

- Evidence MUST NOT contain provider secrets or user transcripts.
- Evidence MUST label each inference as real or mock.

## 6. Open owner decisions {#SPEC-ASSTACC-06~draft}

**ID:** SPEC-ASSTACC-06~draft

Each item is open. This document records none of them as decided.

1. The comparison set (R7).
2. The meaning of "the local model servers" (R6).
3. The connector standards (R3).
4. The stop semantics (R11).
5. The issue-filing rule.
6. The location of the API surface (R9).
7. The stabilization rule for promotion (R12).
