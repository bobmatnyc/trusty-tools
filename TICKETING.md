# TICKETING.md — trusty-tools ticketing standard

Standard of record for every issue in this repository. The `ticketing` agent
reads this before any create, label, comment, or transition, in any tracker. It
overrides the `tm-ticketing` skill defaults and the per-machine
`agents.ticketing` block in `~/.trusty-tools/trusty-mpm/config.yaml`. A value
this file does not state falls through to those, in that order.

Generated 2026-09-22 from the live repository state (`gh label list`, the open
milestones, the owner's projects) plus `CLAUDE.md` and `issue-state.yaml`. Edit
any value; nothing regenerates or reformats this file.

## Tracker

- Tracker: `gh` (GitHub Issues), repository `bobmatnyc/trusty-tools`.
- Every issue operation routes through the `ticketing` agent — create, edit,
  label, assign, milestone, comment, reopen, close. A PM or another agent
  running `gh issue` directly is a routing error.
- Pull requests are `version-control`'s, including the PR title and body.

## Labels

**Type — exactly one:** `bug`, `enhancement`, `refactor`, `chore`,
`documentation`, `epic`.

**Component — one or more**, chosen from the file paths the finding cites, never
from the harness the session runs under. **This repository's stack unit is the
Cargo crate** (`crates/<name>/`), so a component label names a crate or one of
the subsystem labels below. Resolve abbreviations against `CLAUDE.md`'s
"Abbreviations & Aliases" table first.

Crate labels: `trusty-assistants`, `trusty-agents` (the trusty-assistants
crate's label before #11632 renamed the crate; older issues still carry it),
`trusty-agents-common`, `trusty-agents-local`,
`trusty-analyze`, `trusty-architect`,
`trusty-bm25-daemon`, `trusty-browser`, `trusty-channels`, `trusty-code`, `trusty-code-gui`,
`trusty-code-tui`, `trusty-common`, `trusty-computer`, `trusty-console`, `trusty-controller`,
`trusty-crate-contracts`, `trusty-embedderd`,
`trusty-embedderd-py`, `trusty-events`, `trusty-filer`, `trusty-gworkspace`, `trusty-installer`,
`trusty-markdown`, `trusty-mcp`, `trusty-memory`, `trusty-mpm`, `trusty-okf`, `trusty-review`,
`trusty-progress`, `trusty-publish-guard`, `trusty-search`, `trusty-secrets`, `trusty-sld-lint`,
`trusty-summarizer`, `trusty-websearch`, `tc-services`, `cto-assistant`.

trusty-git-analytics and trusty-audit are tracked in bobmatnyc/trusty-git-analytics.

Subsystem labels for paths no crate owns: `ci`, `daemon`, `deps`, `dx`,
`launchd`, `mcp`, `monitor`, `ops`, `performance`, `spec`, `test`, `ui`.

**When no component label fits the path, apply none** and post
`no-component-label: <reason>` as a comment in the same dispatch — the prefix is
parsed literally, so keep it byte-for-byte, and write the reason as "no crate
owns `<path>`" since crates are this repository's unit. That comment is what
makes the absence legitimate; `tm issue audit` reads it and prints
`component label  SKIP  <reason>` instead of FAIL.

**Priority — optional:** `P0` (drop everything), `P1` (high), `P2` (medium),
`P3` (low). Applied when the issue text asserts severity, or when the triager
assesses significant user or operator impact. Owner ruling, 2026-09-30
(Bob, ruling 188).

**Workstream — one:** `ws/<session-name>`, the filing session's. Always a
label, never a milestone.

**Other labels in use**, applied when they describe the issue: `blocked`,
`breaking-change`, `closed:sweep`, `do-not-merge`, `duplicate`, `bug:regression`,
`release`, `release-cleanup`, `security`, `self-improvement`, `tech-debt`,
`wont-do`.

**Not part of this standard, and never applied by the agent:** the
`unicorn:*` family, `blast:*`, `approval:*`, and `T2`–`T4`. These belong to the
Unicorn Factory and PR-tier tooling, which set them themselves.

**Creating a missing label is allowed** after `gh label list -R
bobmatnyc/trusty-tools --limit 200` confirms it is absent — report what you
created. Run `tm issue seed-labels` first; it is idempotent and creates the four
`status:*` labels, `trusty-mpm`, and `ws/<session>`.

## Milestones

Live titles, as of generation:

- Crate backlogs: `Backlog · agents`, `Backlog · analyze/review`,
  `Backlog · architect`, `Backlog · browser`, `Backlog · code`,
  `Backlog · console`,
  `Backlog · embedderd`, `Backlog · installer`, `Backlog · mcp`,
  `Backlog · memory (triaged)`, `Backlog · mpm/core`, `Backlog · search`,
  `Backlog · tc-services`.
- Version milestones: `trusty-mpm 2.0.0`,
  `trusty-mpm 2.2.0`, `trusty-mpm 2.3.0`,
  `trusty-mpm 2.4.0`.
- Epic milestones: `Issue management` (#94) — issue-management work and its
  follow-ups; `Instructional content` (#95).
- Themed: `Advisory exception review — 2026-09`,
  `Fail-open & silent-success fixes · mpm/core`,
  `Session, worktree & daemon lifecycle · mpm/core`, `trusty agents mvp`,
  `trusty-agents 1.0 — assistant platform`,
  `trusty-code R1 · Reliable independent core`,
  `trusty-code R2 · Shared instructions, agents & skills`,
  `trusty-code R3 · MCP & channel interoperability`,
  `trusty-code v0.7.0 · Claude Code TUI parity + PM-delegated coding tasks`,
  `trusty-mpm dashboard — machine-wide event visualization (DOC-73)`.

Read the live list from `tm issue standard` rather than this snapshot before
filing; never hand-type a title neither source printed.

**Selection rule, in order:**

1. The parent's milestone, when the issue is a sub-issue.
2. Otherwise the owning crate's `Backlog · <crate>` milestone.

There is no default milestone setting; this rule decides.

**A bug never inherits a feature milestone.** When the parent's milestone is a
feature milestone (an even trusty-mpm minor, such as 2.2.0 or 2.4.0), a new
`bug` issue goes to the next odd trusty-mpm minor if users meet the bug and it
needs an early fix, and otherwise to the owning crate's `Backlog · <crate>`
milestone.

**Unset milestone:** file with none and post `no-milestone: <reason>` as a
comment in the same dispatch. An issue holds many labels and exactly one
milestone, so a workstream parked there evicts the real slot.

## Release milestones (odd = bugfix, even = feature)

**trusty-mpm minor versions:** odd minors carry bug fixes and even minors carry features. 2.3.0 is a bug-fix release; 2.2.0 (compression) and 2.4.0 are feature releases. The number 2.1.0 is skipped. The rule covers the minor versions of trusty-mpm only: it does not govern patch numbers or the release lines of other crates. The patch-number rules below stay as they are.

Each crate maintains two types of patch-release milestones (owner convention 2026-09-24):

**Bugfix milestones** use the next odd patch: `<crate> <version> · bugfix`. The `<version>` is the next odd patch above the crate's current `Cargo.toml` version — an even patch goes up by 1, and an odd patch goes up by 2. Examples: 0.57.0 → 0.57.1, 0.52.1 → 0.52.3. A `bug`-labelled issue moves into the bugfix milestone only when it has no milestone or sits in a `Backlog · …` milestone. A bug already in any other milestone (epic, feature release, cross-harness) stays there and is listed as HELD for the owner. An odd-patch release ships from its bugfix milestone.

**Feature milestones** use the next even patch: `<crate> <version> · feature`. Examples: trusty-search 0.54.3 → 0.54.4, trusty-code 0.8.3 → 0.8.4. Feature and enhancement issues go here.

**Rollover rule (PM default):** when an odd-patch release ships, bugs still open in its bugfix milestone move to the next odd patch's bugfix milestone.

**Milestone closure on publish (owner ruling 2026-09-25):** when a release publishes, close its milestone the same day and move any issue still open in it to the next milestone of the same kind (bugfix or feature); the release report names the moved issues. An issue whose fix shipped in that release and only awaits live verification (Merged, awaiting Deployed) stays in the closed milestone.

## Projects

Status and membership live on project #45 (`trusty-tools-master`), owner `bobmatnyc`.

**Selection rule:** all issues attach to project #45 (trusty-tools-master); the Crate field names the owner.

The per-crate projects (#22-#29, #38-#39, #42-#44) are superseded: their Todo/In Progress/Done values go
stale once Status moves to #45. They are closed (`gh project close <n>`, reversible with `--undo`) after
one release soak; until then no new issue is attached to them.

**Attach by number and owner**, never by title (#7952 — the title form exits 0
and attaches nothing):

```bash
gh project item-add 45 --owner bobmatnyc --url https://github.com/bobmatnyc/trusty-tools/issues/N
```

## Relationships

- Parent/child: GitHub's native sub-issue API — `gh issue create --parent <n>`,
  `gh issue edit <n> --parent <p>`.
- Sequencing: GitHub's native blocked-by dependency API.
- PR → issue keyword: `Refs #N`, **never** `Closes #N` (fixed; see below).
- "Companion", "related", and a prose task list are not relationships. Use a
  sub-issue, a blocked-by, or nothing.
- Every relationship the brief names is set on the call that files the issue and
  reported. One left for a follow-up pass does not exist.

## Lifecycle

Status lives in the `Status` single-select field on project #45 (trusty-tools-master), not in labels.
The board's nine options, in order: Backlog, Ready for Development, In Development, In PR, On Preview, Merged,
On Prod, Published, Won't Do. The lifecycle stage names below map to them as follows; "Deployed" means On Prod.
On Preview has no lifecycle stage and is not set by the workflow. Won't Do is for issues closed as not planned.

| Lifecycle stage | Board option | `status:*` label |
|---|---|---|
| Backlog | Backlog | none |
| Groomed | Ready for Development | none |
| In development | In Development | `status:in-progress` |
| Development complete | In PR | `status:coded` |
| Merged | Merged | `status:merged` |
| Deployed | On Prod | `status:tested` |
| Published | Published | none |
GitHub's open/closed state is separate. Two date fields, `Deployed on` and `Published on`, record those stages.

**Hand-maintained period (owner ruling fc).** The migration and the tooling follow-ups (`tm issue
transition`, `tm pr open`, `tm issue current/states/repair`, `tm issue standard/audit`, release tooling) are
pending. Until they land, the `status:*` labels and the Status field are both maintained by hand, and the
labels stay authoritative for the tools (label mapping in the table above). The labels are removed
at migration and deleted after one release soak.

| Status | Entry condition | Moved by | Evidence |
|---|---|---|---|
| Backlog | Issue created | auto-add workflow, ticketing agent | none |
| Groomed | Selected for work | ticketing agent, on PM instruction | selecting session in a comment |
| In development | Engineer session claimed it | PM at dispatch | claim comment: session, short id and date |
| Development complete | PR open, `Refs #N` | `tm pr open` | PR link |
| Merged | PR squash-merged | version-control, after a `MERGED` read | squash SHA, main CI run |
| Deployed | Runs in an installed binary | live-verifying session | what was run, what it printed |
| Published | Version on crates.io | release tooling (`local-ops`) | crate, version, URL |

A branch or path install counts as live proof but sets Deployed only once the change is Merged.

**Order.** Status holds the furthest stage reached and moves forward only. A stage reached out of order
sets Status only if it is further than the current value; the other stage is recorded in its date field
and an evidence comment. A failed live check returns Status to In development (follow-up PR open) or
Development complete. Crate class sets which stages exist: library skips Deployed; binary that publishes
has all; `publish = false` binary stops at Deployed; docs, CI and scripts stop at Merged.

**Crate class comes from Cargo.toml.** A crate with `publish = false` never reaches Published; a crate
with no binary target never reaches Deployed. Read the manifest at the time; this file holds no copy of the
table. `publish = false` today: `tc-services`, `trusty-code-gui`, `trusty-crate-contracts`,
`trusty-filer`, `trusty-okf`, `trusty-publish-guard`.

**Close bar, by test-ladder rung** (`CLAUDE.md`, "Rust Test Ladder"):

- Rung 1-3, docs, CI: close at Merged, `--note "PR #M squash <sha>"`. Docs-only closes on merged-text
  evidence: the squash SHA plus confirmation the text is present on `origin/main` at the cited file/symbol.
- Rung 4-6: close at Deployed, with the live evidence in the note.
- At every rung the note lists each acceptance criterion with its evidence and
  the follow-up issue numbers, or "none" ("Title and body", below).
- Published is set later, on the already-closed issue, by release tooling. It never reopens an issue.
- A merged fix that fails live verification stays open, at Merged, until a follow-up PR is open.

**Epics.** Required at 3 or more deliverables, 2 or more PRs, or 2 or more crates; single-PR,
single-crate work stays a plain issue. Children are native sub-issues. The epic's Status is the lowest
child Status, at least Groomed once selected, never set by hand. It closes when every child is closed.
The ticketing agent recomputes it on each child transition. The tracker/phase pattern below applies on top
of this when the work has a gate between stages.

**Intake.** A factory session takes its next issue with `tm issue next`: an open issue with a ready board Status or a ready
`status:*` label, acceptance criteria, and no other assignee. Rule, ranking and label mapping:
[docs/reference/issue-next.md](docs/reference/issue-next.md).

**Labels.** `status:*` labels are retired after the hand-maintained period. `ws/<session>`, type,
component and priority labels stay. Target commands: `tm issue transition N <Status>` writes the field;
`tm issue current N` reads it. `issue-state.yaml` is the state model until the tooling lands.

## Comment conventions

| Event | Comment posted | It carries |
|---|---|---|
| In development (claim at dispatch) | yes | The claim line in ["Issue ownership"](content/skills/tm-ticketing.md#issue-ownership) |
| Development complete | yes | The PR link |
| Merged | yes | The squash SHA, and the post-merge CI run on main |
| Deployed | yes | What was run against the installed binary and what it printed |
| Published | yes | Crate, version, and crates.io URL |
| Close | yes, as `--note` | `PR #M squash <sha>` for rung 1-3; the live evidence for rung 4-6 |
| Blocked | yes | The blocker, its impact, and the unblock criteria |
| No component label | yes | `no-component-label: <reason>` |
| No milestone | yes | `no-milestone: <reason>` |
| Review verdict | only when it changes the issue's state | The verdict and the resulting state |
| Polling / progress | no | — |

Every issue body and every comment ends with the attribution line below.

## Behaviour settings

| Setting | Value |
|---|---|
| `comment_on` | claim, Development complete, Merged, Deployed, Published, close, blocked, `no-component-label`, `no-milestone` |
| `transitions` | automatic and event-driven — the agent that observed the event owes the label pass in that dispatch; nothing sweeps later |
| `assign` | `--assignee @me` on creation |
| `set_milestone` | yes, on the creating call |
| `set_project` | yes, on the creating call |
| `create_missing_labels` | yes, after `gh label list` confirms absence; `tm issue seed-labels` first |
| `dedupe_strictness` | strict — search open AND closed on all four keys below before every filing; `COMMENT` beats `NEW` whenever an open issue covers the same defect |
| `comment_verbosity` | pointer-first — links and the decisive line; evidence inline only where the reader cannot act without it |
| `rollup_issue` | [#8021](https://github.com/bobmatnyc/trusty-tools/issues/8021) |
| `pr_issue_link` | `Refs #N` (fixed) |
| `status_on_creation` | Backlog — filing is not a dispatch; In development waits for a brief that says work starts now |
| `audit_after_filing` | yes — run `tm issue audit <N>` and paste its output into the report |
| `epics.title_format` | `[EPIC <epic#>] <outcome>` for the tracker (created `[EPIC]`, renamed once the number is known); phases `[EPIC_<epic#> PHASE_<n>] <what>`; a phase's PR `<type>(<scope>): [EPIC_<epic#> PHASE_<n>] <subject>` |
| `epics.tracker_autoupdate` | `true` — `<!-- phases:start -->` regenerated wholesale, `<!-- deferred:start -->` amended, nothing outside the markers touched |
| `epics.update_triggers` | phase opens, phase closes, phase blocks/unblocks, item deferred or landed, a phase's Status changes (`tm issue transition` on a phase regenerates the block itself, #8448) |
| `research_docs_path` | `docs/research/<effort>/` — trackers link to the doc; no issue body carries findings |
| `component_unit` | Cargo crate (`crates/<name>/`) |
| `followups.budget_per_phase` | `2` |
| `followups.severity_floor_for_standalone` | `HIGH` |
| `followups.tracker` | the epic's Follow-ups checklist; `rollup:#8021` when there is no epic |
| `followups.due_within_days` | `14` |
| `staleness.stale_after_days` | `30` |
| `staleness.close_stale_after_days` | `60` |
| `staleness.exempt_labels` | `keep`, `paused`, `blocked` |
| `staleness.exempt_when_milestoned` | `true` |
| `staleness.close_idle_milestoned_backlog_after_days` | `30` — milestoned, Status Backlog, no PR, no activity; closes as not planned (see Staleness) |
| `staleness.decision_request` | digest — one comment per epic tracker, never a question per issue |
| `coverage` | every open issue belongs to an epic or to a `Backlog · <area>` milestone |

**Claim reclaim.** Another session takes a claimed issue only when the claim is
provably stale. What stale means, and the check before every claim, start,
resume and push: ["Issue ownership"](content/skills/tm-ticketing.md#issue-ownership).

## Epics — trackers and phase issues

The pattern is [`docs/reference/tracker-phases-pattern.md`](docs/reference/tracker-phases-pattern.md),
committed verbatim. Read it before creating a tracker. Use it only when the work
has a **gate** between stages — one stage verified, soaked, or deployed before
the next starts. No gate means no tracker; one issue with a task list costs less.

- Tracker title: `[EPIC <epic#>] <the outcome, in plain words>`. Label `epic`.
- Phase title: `[EPIC_<epic#> PHASE_<n>] <what this phase does>`, where
  `<epic#>` is the tracker's own issue number.
- Phase PR title: `<type>(<scope>): [EPIC_<epic#> PHASE_<n>] <subject>`. The
  tag follows the conventional prefix, because `cliff.toml` drops a subject
  that opens with a bracket from the release notes. `tm pr open` adds the tag
  itself when the body's first link line names a phase issue (#9571).
- Create the tracker FIRST titled `[EPIC] <outcome>`, read its number back, and
  rename the title in place before filing phase issues — they cannot go in the
  same batch. Link them as **native sub-issues**, never a markdown task list.
- Tracker body, three zones and three maintenance rules: everything above the
  markers is authored once; the `<!-- phases:start -->` block is regenerated
  wholesale from child-issue state; the `<!-- deferred:start -->` block is
  amended deliberately. **Nothing outside the markers is ever touched.**
- The `Gate` column is what justifies using the pattern at all. An empty
  Ordering section means the work did not need it.
- Five update triggers, and only these: a phase opens, a phase closes, a phase
  blocks or unblocks, an item is deferred or a deferred item lands, a phase's
  Status changes (the block's State cell shows it; `tm issue
  transition` on a phase regenerates the block as a side effect, #8448). Not
  on PR open, merge, commit, or review.
- Phase numbers are assigned once, never renumbered, never reused. A phase
  inserted later between 2 and 3 is `PHASE_6`; the table says where it runs.
- The tracker closes when every phase is closed and each outcome is verified,
  with a closing comment mapping O1..On to evidence, one line each.

Live trackers in this repository: [#8380](https://github.com/bobmatnyc/trusty-tools/issues/8380) — milestone
"Issue management" (#94), sub-issues [#8376](https://github.com/bobmatnyc/trusty-tools/issues/8376) and
[#8379](https://github.com/bobmatnyc/trusty-tools/issues/8379); and [#8378](https://github.com/bobmatnyc/trusty-tools/issues/8378) — milestone "Instructional
content" (#95). Both predate this naming and keep their existing titles; new
trackers use the form above.

## Research

- `research_docs_path`: `docs/research/<effort>/`.
- An epic is created from prior research. **How** the research happens stays
  flexible; **what** it produces is a committed document at that path, and the
  tracker links to it.
- No issue body carries findings, evidence dumps, or analysis. That is what
  makes "Epic #8380, work on phase 5" a complete instruction: the context is in
  the repository, readable by any contributor, and it outlives the tracker.

## Follow-ups

This repository carries 400+ open issues; it got there through follow-ups, one
reasonable filing at a time. The policy is **critical or independently
schedulable, always linked, always dated, always budgeted** — not "no follow-up
issues", which loses the critical ones, and not "critical only" without
linkage, which loses the epic.

A follow-up becomes a **standalone issue** only when it is `HIGH` or above AND
within the budget of **2 per phase issue**. When it is, it carries all four:

1. Its trigger — `Refs #<phase issue>` and the PR that surfaced it.
2. A native sub-issue link to the epic.
3. A `P0`–`P3` label.
4. A milestone, or a `due-by: <YYYY-MM-DD>` line within 14 days. An
   issue-management follow-up takes the `Issue management` milestone.

Everything else — below `HIGH`, or past the budget — is a checklist line on the
epic's Follow-ups tracker, or on rollup
[#8021](https://github.com/bobmatnyc/trusty-tools/issues/8021) when the work has
no epic. Report the budget spent and what was routed to a tracker instead.

## Staleness

At **30 days** with no activity and no milestone, the agent labels `stale` and
posts ONE triage comment naming its recommended disposition with evidence:

| Disposition | Evidence it carries |
|---|---|
| CLOSE | The code path is gone, or a merged PR superseded it — cite the PR |
| SUPERSEDE | The newer issue, linked; this one closes against it |
| KEEP | Why it still matters, and a re-dating |

At **60 days** it closes with a note, unless the issue is pinned to a milestone
or carries `keep`, `paused`, or `blocked`.

**Idle milestoned backlog (owner ruling 2026-11-14, Dm5).** A milestoned issue
closes as not planned at **30 days** when all of these hold: its Status is
Backlog, it has no linked or open PR, and it has no activity. Activity is a
comment, a label or state change, or a linked PR by anyone other than an
automated sweep. The sweep skips issues that carry `keep`, `paused`, `blocked`,
`epic`, or `status:in-progress`. The closure sets Status to Won't Do and carries
`closed:sweep`. Anyone may reopen the issue with a comment saying why.

🔴 **A sweep closure carries `closed:sweep`** (owner ruling 2026-09-27) — age,
staleness, duplicate, or obsolete dispositions all count. A fix closure comes
from a merged PR and never carries `closed:sweep`.

🔴 **A human decision is requested as a digest, never per issue.** Group the
recommendations per epic and post them as one comment on that epic's tracker.
The sweep is `tm-issues-prune`'s Prune phase; this section is the policy it
applies.

## Coverage and metrics

- Every open issue belongs to an epic or to a `Backlog · <area>` milestone. One
  with neither is a standard violation the audit reports.
- The project board is filtered by epic; the epic tracker is the single view a
  human reads.
- `metrics:` — open count per epic, follow-ups per phase issue, stale count,
  median age of open follow-ups. These are the contract for the `tm issue audit`
  / `issue_audit_recent` integration, not something implemented today.

## Dedupe and promotion

**Search keys**, all four, open and closed, before every filing — the rationale
is in [`docs/reference/issue-search-keys.md`](docs/reference/issue-search-keys.md):

1. Test name — `execute_doctor_against_test_daemon`.
2. Panic or error text — the literal message, including a `thiserror` Display
   string.
3. Affected symbol — `WatcherManager::reconcile`.
4. Crate — `-p trusty-search`, abbreviations expanded first.

A fifth pool: the 2026-08-14 "1.3.8 backlog reset" closed 277 issues on age, not
on verification. A hit there is prior art worth reading.

**Dispositions**, exactly one per finding, reported by name: `COMMENT`,
`REOPEN`, `NEW REGRESSION`, `NO TICKET`.

**What never becomes its own issue here:**

- A `code-critic` / `code-analyzer` / trusty-review finding below HIGH.
- A self-improvement or post-mortem finding — the `self-improvement` label,
  `tm-postmortem` output, `report_bug` / `preview_bug_report`, or an agent's
  "Improvement recommendations" block.
- A PM or agent "Prompt feedback" addendum item.

Each one that meets the PM's Completion Standard fix bar (`tm-workflow`) is
fixed in the surfacing PR. Any other is one comment on the PR or existing
issue, dropped, or logged as a dated comment on the rollup issue
[#8021](https://github.com/bobmatnyc/trusty-tools/issues/8021), deduplicated
against earlier comments — never a fix round of its own. HIGH+ or independently schedulable work
may still be filed — search first.

## Title and body

- **Title:** `<type>(<crate>): <what is wrong or wanted>`, under ~70 characters.
  `fix(trusty-search): watcher misses renames on external volumes`, not "Bug in
  system".
- **Body:** the defect or outcome, the decisive evidence, and one to four
  acceptance criteria as a labelled `Acceptance criteria:` list (rule below).
  Nothing else. No structured headings. Point at
  a linked issue, spec, ADR, or PR rather than restating it. Cite file and
  symbol — `agent_source.rs::autodeploy_agents` — never line numbers. Past a
  short screen it is over-written.
- A `bug` body states its confidence state (Observed / Reproduced / Inferred /
  Speculative). A feature, task, epic, or spec issue carries no confidence line.
- Three shapes may run longer, for evidence and never for narrative: an `epic`
  (child checklist and the scope boundary between children), a security issue
  (impact, affected versions, disclosure state), and a research or audit issue
  (its evidence inventory).
- Every reference renders as a clickable markdown link, never a bare number.

**Acceptance criteria.** Every bug, feature, task and epic issue states one to
four testable acceptance criteria, each a check that can fail for a named
reason; an epic states them on its phase issues. They set the good-enough bar:
the issue closes when each criterion has evidence. Anything beyond the bar
becomes a follow-up issue filed at close, with its own criteria and the
`stretch` label; it never widens this issue's scope. The closing note lists
every criterion with its evidence, plus the follow-up issue numbers or "none".

The issue templates carry it as an `## Acceptance criteria` heading. `tm issue
audit` warns when a body has neither form; it becomes a failure one release
later (#11469).

## Symptom Titles and Area Labels (owner decision, 2026-09-27)

1. **Title states the observed symptom**, never the cause or the fix. Good:
   "index remove deletes the wrong index when TRUSTY_INDEX is set". Bad:
   "value_source ignores -i".
2. **Body carries three sections:** Symptom, Evidence, and Suspected cause.
   Suspected cause is optional and labeled a hypothesis, never a diagnosis.
3. **Every issue carries exactly one `area:` label**, from this fixed set:

   | Label | Area |
   |---|---|
   | `area:pm-guard` | Command/write authorization guard allow-deny logic (not secret heuristics) |
   | `area:secrets` | Credential/secret detection, storage and redaction, wherever it runs |
   | `area:worktree` | Worktree creation, reclaim, disk usage, provisioning, orphan sweeps |
   | `area:build-lease` | Build slots, the builder cap, target-dir capacity, build disk budget, test-run concurrency |
   | `area:session-lifecycle` | Session/tmux launch, resume, pause, pane, statusline, project registry |
   | `area:daemon-launchd` | Daemon start/stop/restart, launchd plists, orphaned processes, daemon-client deadlines |
   | `area:release` | Version bumps, publish, changelog gates, version parity, PR merge/auto-merge/gate mechanics |
   | `area:ci` | GitHub Actions pipeline configuration and health, Dependabot |
   | `area:test-hermeticity` | Flaky, hanging, non-deterministic or state-polluting tests |
   | `area:memory-daemon` | trusty-memory internals: dream/consolidation, KG, palace locks, drawer loss |
   | `area:memory-import` | kuzu-memory import/export review workflow |
   | `area:search-index` | trusty-search indexing, embedding, reindex, vector integrity, and its own daemon |
   | `area:agent-platform` | trusty-code / trusty-assistants harness and roster |
   | `area:agent-prompts` | Agent briefs, base-agent rules, skill, doc and PM-instruction wording, prompt-feedback rollups |
   | `area:channels` | Slack/Telegram front door and channel routing |
   | `area:other` | Fallback when no area above fits |

4. **Tie-break: label the area where the symptom shows**, never where the fix
   will land. A guard refusal triggered by a secret heuristic is
   `area:secrets`, not `area:pm-guard`.
5. **If `area:other` exceeds 5% of open issues, propose a new area** instead
   of growing the fallback.
6. **Status reports give issues opened and closed per area per day.**

## Attribution

Every issue body and every issue comment ends with exactly one line, no preamble
around it:

```
🤖🤖🤖 Generated with trusty-mpm — https://github.com/bobmatnyc/trusty-tools
```

Commit and PR footers come from the `attribution` key tm writes into the
provisioned Claude Code settings — not from this file.

## Fixed regardless of this file

- **`Refs #N`, never `Closes #N`.** A merge must not auto-close an issue nobody
  has verified live. The one-off `Closes` is the deliberate `tm pr open
  --closes` flag, chosen per PR.
- **`trusty-mpm` is a component label, never a lifecycle one**, and never a
  marker for which session surfaced a finding. It applies only when the code at
  fault sits under `crates/trusty-mpm/` or the tm CLI's own release tooling.
