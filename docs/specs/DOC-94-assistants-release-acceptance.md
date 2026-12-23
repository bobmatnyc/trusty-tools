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
| M2 | Continuity, memory, identity, delegation, self-organization | R2, R4, R5, R11, R12 (criteria 1 to 7 in section 4.4) |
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
- **R12 filing and promotion.** The numbered criteria in section 4.4 define the checks.

### 4.3 M3 — connectors, write actions, container, comparison

- **Connectors** load on demand by declared capability, with per-assistant credential scope and reconnect. Remote MCP is covered.
- **Write actions** are draft-only and sit behind an approval step.
- **Container.** A pinned image with a persistent volume, backup, restore and rollback.
- **Comparison.** Owner-approved journeys are run and scored on completion, corrections, latency and interaction count.

### 4.4 R12 — self-organization: accepted direction, proposal and criteria

#### Accepted direction: content as code

**Accepted direction.** Assistants treat content like code: modeling plus NLP make content handling deterministic, which gives speed and stability. Filing, promotion and indexing behave like a build over content. The same input yields the same result, and an unchanged input costs nothing to re-process. This is the design and acceptance level only; the detailed model is in the proposal below.

#### Proposal

**Proposal (not accepted).** Converged with the accepted direction. Nothing in this subsection is a requirement until it is accepted. The numbered criteria under "Acceptance criteria" are testable now.

**Proposed typed model.**

| Entity | Fields | Notes |
|---|---|---|
| Domain | id, label | top-level grouping |
| Initiative | domain, id, hub (README) | one hub README per initiative |
| CanonicalDoc | path, content_hash, role=canonical | marked by `role: canonical` front matter, not by file name |
| WorkingDoc | path, content_hash, kind (draft, copy, version, report) | non-canonical project documents |
| MeetingNote | iso_week, date, series, slug | series is a front-matter field |
| Instruction | scope (global, domain, initiative) | stored in the assistant's stores, not the project tree |
| Reference | source, kind | links a derived file (for example an export) to its source |
| Promotion | source_hash, canonical (bool), supersedes (optional hash), approved (optional {by, at}) | canonical and supersedes describe the document; approved records the human decision; the fields are independent |

**Path function.**

- Project document: `projects/<domain>/<initiative>/<slug>.md`. A new file gets a lower-kebab slug. An update keeps the existing file name and case (no renames).
- Initiative hub: `projects/<domain>/<initiative>/README.md`, created if absent. The canonical document is marked by `role: canonical` front matter, not by file name.
- Meeting: `projects/meetings/<ISO-year>-W<ww>/<YYYY-MM-DD>-<slug>.md`. The week is computed from the date (ISO calendar). A meeting series is a front-matter field, not a subtree. An undated meeting is queued, never guessed.

**Signals.**

| Class | Signals | Decides |
|---|---|---|
| Deterministic | path, extension, depth, date prefix, ISO week, version, draft or copy suffix, doc-kind hint, explicit domain or initiative front matter | everything they can resolve, first |
| NLP against the project ontology | content | domain and initiative; series, canonical and supersedes are proposed only |
| Human only | approval | `approved` |

**Ambiguity rule.** Two or more candidates within a threshold, or a base name already present elsewhere, is ambiguous. Existing documents stay untouched, nothing is written at a guessed path, and `{input_hash, candidates, reason}` is queued. Resolution writes a deterministic override (front matter or ontology alias), so the next replay resolves with zero model calls. Same-named initiatives under different domains are the common trigger.

**Content-hash cache.** Key: (hash of normalized bytes, ontology version, instruction hash). Value: `{domain, initiative, doc_kind, target_path, source}`. The cache lives in the assistant's stores, not the project tree.

- On a hit: no model call, no write, no mtime change, no index update.
- On a miss: deterministic signals first, then at most one inference. Write only if the target bytes differ. Reindex only changed hashes.

**Proposed synthetic UAT fixture.** Invented domains `orchard` and `harbor`. Existing tree:

```
projects/orchard/seed-tracking/{README.md, SEED-PLAN.md}
projects/orchard/irrigation/{README.md, irrigation-model.md, irrigation-model-v2.md, irrigation-model.html}
projects/orchard/reports/README.md
projects/harbor/dock-scheduling/{README.md, dock-rules.md}
projects/harbor/reports/README.md
projects/harbor/NOTES-LOOSE.md
projects/meetings/2026-W10/{README.md, 2026-03-03-orchard-sync.md}
projects/archive/2026-02-01-seed-obsolete/old-plan.md
```

| # | Input | Expected |
|---|---|---|
| 1 | New document naming orchard/seed-tracking | `projects/orchard/seed-tracking/seed-variety-shortlist.md` |
| 2 | Edit to `SEED-PLAN.md` | same path; name and case kept |
| 3 | Unchanged re-ingest of 2 | 0 file changes, 0 model calls |
| 4 | "irrigation model v3", no initiative named | `projects/orchard/irrigation/irrigation-model-v3.md`; v2 kept; supersedes proposed; approved empty |
| 5 | HTML export of a document | placed beside the `.md` with a Reference, not a duplicate |
| 6 | "quarterly report", no domain signal | queued ambiguous (orchard/reports vs harbor/reports); nothing written |
| 7 | Dock rules update with the same base name | same path; existing kept |
| 8 | Loose harbor root note about docks | queued move proposal; file left in place |
| 9 | Meeting dated 2026-03-17 | `projects/meetings/2026-W12/2026-03-17-<slug>.md` |
| 10 | Meetings dated 2026-03-09 and 2026-03-08 | `2026-W11` and `2026-W10` |
| 11 | Undated meeting | queued; no write |
| 12 | Series meeting dated 2026-03-17 with `series` | same path as 9; series in front matter |
| 13 | New initiative in harbor | hub README created; canonical unset |
| 14 | Promote `dock-rules.md` | `{canonical: true, supersedes: none, approved: none}`; active only after approval |
| 15 | Input identical to an archived document | queued; not recreated |
| 16 | Domain-scope instruction | stored as `Instruction{scope: domain}`; not in the project tree |

Measurements: the cold run records latency and model-call count (calls are expected only where no deterministic signal exists). A repeat run on the same inputs makes 0 file changes and 0 model calls, and leaves the queue unchanged.

#### Acceptance criteria

These criteria define R12 acceptance. Each is testable now.

1. **Two-project filing.** Given mixed inputs from two projects, the assistant infers the project for one document and one instruction and files each under that project only. Nothing crosses projects.
2. **Search without a manual step.** A working document is found by search with no manual index step.
3. **Authoritative OKG copy.** After the stabilization rule is met, the document is promoted into OKG sources and the OKG copy is authoritative. Search after promotion returns the OKG source and no stale working copy.
4. **Unchanged replay.** Re-running filing over unchanged input makes zero file changes and zero added model calls. A changed input re-files only that item.
5. **Ambiguity.** When a match is ambiguous, existing documents are kept unchanged until the ambiguity is resolved. No document is overwritten, moved or merged.
6. **Promotion properties.** OKG promotion records canonical or supersession status and approval as separate properties. A document can be canonical without approval and approved without superseding another.
7. **Latency and model calls.** The synthetic UAT measures and records cold and repeat latency and model-call counts for the same filing set. The repeat run makes zero model calls.

## 5. Evidence rule {#SPEC-ASSTACC-05~draft}

**ID:** SPEC-ASSTACC-05~draft

- Evidence MUST NOT contain provider secrets or user transcripts.
- Evidence MUST label each inference as real or mock.

## 6. Open decisions {#SPEC-ASSTACC-06~draft}

**ID:** SPEC-ASSTACC-06~draft

Each item is open. This document records none of them as decided.

1. The comparison set (R7).
2. The meaning of "the local model servers" (R6).
3. The connector standards (R3).
4. The stop semantics (R11).
5. The issue-filing rule.
6. The location of the API surface (R9).
7. The stabilization rule for promotion (R12): time unchanged plus confirmation, manual only, or assistant judgement.
8. The confidence threshold and inbox confirmation flow (R12).
