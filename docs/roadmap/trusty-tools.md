<!-- The block between BEGIN/END GENERATED is rebuilt from GitHub milestones by scripts/roadmap/generate.mjs. Everything outside it is hand-written and kept. -->

# trusty-tools roadmap

This is the one roadmap for every crate in trusty-tools. The release plan
sets the order of the next releases, which come from trusty-mpm and
trusty-secrets. "Milestones by crate", further down, lists every open GitHub
milestone under the crate it belongs to.

## Upcoming features

### Tantivy for file search

trusty-search, the code search service in this repository, plans to move its
word index for file search from memory to Tantivy. Tantivy is a search library
written in Rust that keeps its index in files, so the index can be opened after
a restart instead of rebuilt. The owner has decided on the move; the design is
under review, and there is no product code yet. Work starts after the next
release, and the results are tested against today's search before the switch.

### Kani proofs

Kani is a model checker for Rust: it proves a property for every input within
stated bounds, where a test checks only chosen inputs. A first proof is in
progress as a pilot; it is not on the main branch, and it runs on demand, not
in CI. A proof replaces a test only where it shows the same coverage. See
[the Kani proof layer](#kani-proof-layer-testing-model-release-7-trusty-mpm-240)
below.

## Release plan

trusty-mpm runs your coding sessions and keeps them going. Three releases
come before 2.0.0: one that makes the base lean and dependable, one for
secrets, and one that records every event on one event bus. 2.0.0 then adds
an architect that looks after all of your projects for you. Four releases
follow it: correct savings figures, bug fixes, the remaining features, and
then architect clustering.

The standing rule for trusty-mpm minor numbers: even releases carry features,
odd releases carry bug fixes. It governs the minor number only; patch numbers
follow `TICKETING.md`. trusty-mpm 1.8.0 shipped on 2026-10-10 and 2.0.0 on
2026-12-22; 2.2.0 is the next minor release. The releases come in this order.

| # | Release | What it delivers |
|---|---|---|
| 1 | trusty-mpm 1.8.0 (shipped 2026-10-10) | The base before the architect: content fully extracted, Unix sockets everywhere except the console, worktrees, a smaller starting context, and a pm-guard with only the checks it needs |
| 2 | trusty-secrets 0.1.0 (shipped 2026-10-06) | Secrets as a standalone, public crate with its own releases; trusty-mpm and the console use it |
| 3 | trusty-mpm 1.9.0 (shipped 2026-10-27) | Every event captured on one event bus, in the internal `trusty-events` crate, run as its own supervised daemon over a Unix socket; the console reads from it |
| 4 | trusty-mpm 2.0.0 (shipped 2026-12-22) | The architect |
| 5 | trusty-mpm 2.2.0 | Correct savings figures: compression counts, one savings ledger, a savings trend and Claude prices; every live session on the dashboard; the work already merged for 2.1.0 |
| 6 | trusty-mpm 2.3.0 | Bug fixes |
| 7 | trusty-mpm 2.4.0 | Features: more runtimes, the rest of the dashboard, typed secrets, Architect chat, Claude Code mods, more compression, subagent response budgets, Claude Code hooks in trusty-code and Kani proofs |
| 8 | trusty-mpm 2.6.0 | Planned: architect clustering, so Architects on more than one machine work together as a group on the same projects |

**There is no 2.1.0 release.** The number is skipped: trusty-mpm goes from
2.0.0 to 2.2.0. Work already merged for 2.1.0 ships in 2.2.0. Open bug fixes
moved to 2.3.0. Features and three memory items moved to 2.4.0.

The fix for finding exact identifiers and issue numbers in Trusty Memory
([#14232](https://github.com/bobmatnyc/trusty-tools/issues/14232)) ships
separately, in Trusty Memory's own next release, when ready.

**1. trusty-mpm 1.8.0 — the base before the architect.** Agents, skills and
PM instructions leave the binaries and ship from `content/` with their own
versions. Every trusty service talks over a Unix socket; only the console
listens on the network. Worktrees are tracked in one machine-wide registry and
reclaimed once their work merges. A new session starts with much less context.
pm-guard keeps the checks that stop real harm, and the Claude Code sandbox
takes over the rest.

**2. trusty-secrets 0.1.0 — secrets, as their own crate.** `trusty-secrets`
works on its own, like trusty-memory: it has its own releases and is published
on crates.io. You keep project and owner secrets in it, starting with the macOS
Keychain, and manage them on the console's secrets page. Values stay out of
agent transcripts. trusty-mpm and the console use the crate; they do not
contain it.

**3. trusty-mpm 1.9.0 — every event on one bus.** trusty-mpm, trusty-code,
trusty-agents and trusty-analyze record what they do as typed events on one
event bus. The bus moves out of the console into `trusty-events`, a crate for
trusty components only, run as its own launchd-supervised daemon over a Unix
socket ([ADR-0065](../adr/0065-trusty-events-process-placement.md)). The
console reads from it. `trusty-events` is internal and not published to
crates.io (#10130), so `tctl install` and `tctl
upgrade` skip it; it is built from a checkout. It makes no stability promise
to outside users, and no other crate links it. Shipped on 2026-10-27.

**4. trusty-mpm 2.0.0 — the architect.** Shipped on 2026-12-22. See
"What 2.0.0 brings" below.

**5. trusty-mpm 2.2.0 — correct savings figures.** Anticipated ship date
2027-01-08. Compression is counted correctly for each tool and subagent
([#10973](https://github.com/bobmatnyc/trusty-tools/issues/10973)). Savings go
into one ledger
([#11034](https://github.com/bobmatnyc/trusty-tools/issues/11034)), and the
dashboard shows their trend
([#11038](https://github.com/bobmatnyc/trusty-tools/issues/11038)). Claude
prices are corrected
([#13818](https://github.com/bobmatnyc/trusty-tools/issues/13818)). The
dashboard shows every live session
([#14005](https://github.com/bobmatnyc/trusty-tools/issues/14005)). Work
already merged for 2.1.0 ships in it.

**6. trusty-mpm 2.3.0 — bug fixes.** A release of fixes, including the open
bug fixes moved from 2.1.0.

**7. trusty-mpm 2.4.0 — features.** The features that wait behind releases 5
and 6: a launcher for more runtimes (Codex, OpenCode, Gemini CLI), the rest of
the unified event dashboard, typed secrets, the Architect chat server, and
Claude Code mods. The mods section below has the detail. These also moved here
from 2.2.0:

- compression of MCP, WebFetch and Grep results
  ([#11035](https://github.com/bobmatnyc/trusty-tools/issues/11035))
- subagent response budgets
  ([#11036](https://github.com/bobmatnyc/trusty-tools/issues/11036))
- Claude Code hook support in trusty-code
  ([#13819](https://github.com/bobmatnyc/trusty-tools/issues/13819))
- the Kani proof layer
  ([#13954](https://github.com/bobmatnyc/trusty-tools/issues/13954))
- nine smaller issues

It also takes the features and three memory items moved from 2.1.0, among them
the change of the `task_ref_mode` default to refuse
([#13308](https://github.com/bobmatnyc/trusty-tools/issues/13308)) and the
trusty-code micro mode
([#13775](https://github.com/bobmatnyc/trusty-tools/issues/13775)).

**8. trusty-mpm 2.6.0 — architect clustering.** This release is planned.
Architects on more than one machine work together as a group on the same
projects. The requirements follow after the design.

## What 2.0.0 brings

**An Architect you create with one request.** Ask for an Architect and
trusty-mpm sets one up: a small project of its own, kept as a local git
repository, watching the projects you choose. You can add or remove a
project later. It runs on the latest Opus model.

**Instructions made for supervising.** A normal trusty-mpm session is a
project manager that hands coding work to specialist agents. An Architect
has a different job: it watches sessions, acts directly, and reports what it
saw and what it checked. It gets its own instructions and its own writing
style, so it carries none of the project-manager rules it never uses.

**Chat channels for your projects, starting with Slack.** A project can be
given a channel. When the Architect needs your decision, it sends you the
question there, and your reply goes straight back to it. You no longer have
to be at the terminal to unblock it.

**Careful about who can talk to it.** Messages follow a routing table that
refuses anything not explicitly allowed. At first the only allowed sender and
recipient is the owner. An incoming message can answer a question the
Architect asked, and nothing else: it cannot start work or run commands. If
two answers arrive, the first one counts.

**One Architect for everything.** A single Architect serves every project,
so the same question never reaches you twice.

## How we get there

trusty-mpm 2.0.0 shipped on 2026-12-22. The next trusty-mpm minor release is 2.2.0;
the number 2.1.0 is skipped. The order of the releases is in the "Release plan"
section above.

## Milestones by crate

Every open milestone in the repository, grouped by crate. Crates in the
release plan come first, in release order; the others follow by name, and
milestones that belong to no single crate come last. A milestone with a
published summary shows it with its stage: Now, Next or Later. Other
milestones are listed as links. GitHub supplies the progress counts each time
this section is generated.

trusty-git-analytics and trusty-audit moved to their own repository (bobmatnyc/trusty-git-analytics).

Ship dates are anticipated targets taken from GitHub milestone due dates, not
commitments. TBD means a versioned milestone has no due date yet. Backlog
milestones carry no ship date.

<!-- BEGIN GENERATED: roadmap -->

### trusty-mpm

#### 1.8.0 · Now

trusty-mpm 1.8.0 is the base before the architect. Agents, skills and PM instructions leave the binaries and ship from content/ with their own versions. Every trusty service talks over a Unix socket; only the console listens on the network. Worktrees are tracked in one machine-wide registry and reclaimed once their work merges. A new session starts with much less context. pm-guard keeps the checks that stop real harm, and the Claude Code sandbox takes over the rest.

Anticipated ship date: 2026-10-17 · 75 of 75 items done · [follow on GitHub](https://github.com/bobmatnyc/trusty-tools/milestone/111)

#### 2.2.0 · Later

Smaller scope, set by the owner on 2026-12-24: correct compression counts per tool and subagent (#10973), one savings ledger (#11034), a savings trend on the dashboard (#11038), correct Claude prices (#13818), and a dashboard that shows every live session (#14005). Compression of more result types, subagent response budgets, Claude Code hook support in trusty-code and the Kani proof layer moved to 2.4.0. The merged items from 2.1.0 are listed here for the record and do not hold this release. For trusty-mpm minor versions, even releases are features and odd releases are bug fixes.

Anticipated ship date: 2027-01-08 · 7 of 29 items done · [follow on GitHub](https://github.com/bobmatnyc/trusty-tools/milestone/125)

#### 2.3.0 · Later

Bug fixes, including open items moved from the skipped number 2.1.0. For trusty-mpm minor versions, odd releases are bug fixes and even releases are features.

Anticipated ship date: TBD · 2 of 51 items done · [follow on GitHub](https://github.com/bobmatnyc/trusty-tools/milestone/190)

#### 2.4.0 · Later

Features: Architect ports, typed secrets, installer work, Claude Code mods, the dashboard remainder, and the former runtimes plan (Codex, OpenCode and Gemini CLI under the tmux launcher). Moved here from 2.2.0 on 2026-12-24: compression of MCP, WebFetch and Grep results (#11035), subagent response budgets (#11036), Claude Code hook support in trusty-code (#13819), the Kani proof layer (#13954) and nine smaller issues. For trusty-mpm minor versions, even releases are features and odd releases are bug fixes.

Candidate (not ratified): multi-node trusty-mpm. It waits on a high-level design under docs/research/multi-node/ and human approval; no epic or build exists until the design is accepted. The earlier epic 14019 and its six phase tickets are closed as superseded.

Anticipated ship date: TBD · 10 of 66 items done · [follow on GitHub](https://github.com/bobmatnyc/trusty-tools/milestone/133)

#### cross-harness · Later

Work so trusty-mpm can drive coding harnesses other than Claude Code — Codex and Cursor — each independently usable behind one orchestration layer, without breaking any harness already deployed.

Anticipated ship date: 2026-11-27 · 9 of 9 items done · [follow on GitHub](https://github.com/bobmatnyc/trusty-tools/milestone/99)

Other open milestones:

- [Session, worktree & daemon lifecycle · mpm/core](https://github.com/bobmatnyc/trusty-tools/milestone/64) · 2026-11-13 · 89 of 89 items done
- [1.15.0](https://github.com/bobmatnyc/trusty-tools/milestone/172) · 2026-11-28 · 142 of 174 items done
- [1.16.0](https://github.com/bobmatnyc/trusty-tools/milestone/176) · 2026-12-02 · no items yet
- [Backlog · mpm/core](https://github.com/bobmatnyc/trusty-tools/milestone/55) · Backlog · 1424 of 1516 items done
- [1.7.12 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/137) · TBD · 16 of 16 items done
- [1.7.13 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/144) · TBD · 3 of 3 items done
- [1.8.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/145) · TBD · 3 of 3 items done
- [2.0.1](https://github.com/bobmatnyc/trusty-tools/milestone/155) · TBD · 17 of 18 items done
- [1.11.2](https://github.com/bobmatnyc/trusty-tools/milestone/166) · TBD · 1 of 1 items done
- [1.13.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/170) · TBD · 25 of 25 items done

### trusty-secrets

#### 0.1.0 · Next

trusty-secrets 0.1.0 is secrets as a standalone, public crate with its own releases, like trusty-memory. You keep project and owner secrets in it, starting with the macOS Keychain, and manage them on the console's secrets page. Values stay out of agent transcripts. trusty-mpm and the console use the crate; they do not contain it.

Anticipated ship date: 2026-11-27 · 15 of 15 items done · [follow on GitHub](https://github.com/bobmatnyc/trusty-tools/milestone/123)

Other open milestones:

- [0.1.1](https://github.com/bobmatnyc/trusty-tools/milestone/139) · TBD · 4 of 4 items done
- [0.1.6](https://github.com/bobmatnyc/trusty-tools/milestone/147) · TBD · 13 of 13 items done

### tc-services

Open milestones:

- [Backlog · tc-services](https://github.com/bobmatnyc/trusty-tools/milestone/82) · Backlog · 4 of 4 items done

### trusty-agents

Open milestones:

- [trusty agents mvp](https://github.com/bobmatnyc/trusty-tools/milestone/86) · 2026-10-23 · 27 of 27 items done
- [1.0 — assistant platform](https://github.com/bobmatnyc/trusty-tools/milestone/83) · 2026-10-30 · 41 of 41 items done
- [Backlog · agents](https://github.com/bobmatnyc/trusty-tools/milestone/73) · Backlog · 262 of 295 items done
- [0.39.5 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/100) · TBD · 10 of 11 items done

### trusty-assistants

Open milestones:

- [Trusty Assistants — December 2026 MVP](https://github.com/bobmatnyc/trusty-tools/milestone/182) · 2026-12-31 · 156 of 298 items done
- [Trusty Assistants — January 2027](https://github.com/bobmatnyc/trusty-tools/milestone/191) · 2027-01-31 · 0 of 2 items done

### trusty-code

Open milestones:

- [0.7.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/102) · 2026-10-23 · 5 of 5 items done
- [R1 · Reliable independent core](https://github.com/bobmatnyc/trusty-tools/milestone/54) · 2026-11-06 · 21 of 21 items done
- [R2 · Shared instructions, agents & skills](https://github.com/bobmatnyc/trusty-tools/milestone/59) · 2026-11-06 · 15 of 15 items done
- [v0.7.0 · Claude Code TUI parity + PM-delegated coding tasks](https://github.com/bobmatnyc/trusty-tools/milestone/87) · 2026-11-06 · 40 of 40 items done
- [0.8.4 · feature (TUI on Bedrock/Ergo, 2026-12-18)](https://github.com/bobmatnyc/trusty-tools/milestone/184) · 2026-12-18 · 10 of 12 items done
- [0.9.0 · durable sessions](https://github.com/bobmatnyc/trusty-tools/milestone/188) · 2027-01-14 · 0 of 4 items done
- [Backlog · code](https://github.com/bobmatnyc/trusty-tools/milestone/76) · Backlog · 46 of 64 items done
- [1.0.0](https://github.com/bobmatnyc/trusty-tools/milestone/189) · TBD · no items yet

### trusty-common

Open milestones:

- [0.53.4 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/126) · 2026-10-16 · 15 of 15 items done

### trusty-console

Open milestones:

- [0.12.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/104) · 2026-10-09 · 4 of 4 items done
- [Backlog · console](https://github.com/bobmatnyc/trusty-tools/milestone/77) · Backlog · 45 of 51 items done
- [0.13.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/152) · TBD · 4 of 4 items done
- [0.14.5 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/183) · TBD · 3 of 3 items done

### trusty-embedderd

Open milestones:

- [Backlog · embedderd](https://github.com/bobmatnyc/trusty-tools/milestone/78) · Backlog · 8 of 8 items done

### trusty-installer

Open milestones:

- [Backlog · installer](https://github.com/bobmatnyc/trusty-tools/milestone/79) · Backlog · 26 of 37 items done

### trusty-memory

Open milestones:

- [0.28.4 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/127) · 2026-10-16 · 8 of 8 items done
- [0.33.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/146) · 2026-10-22 · 7 of 7 items done
- [Backlog · memory](https://github.com/bobmatnyc/trusty-tools/milestone/57) · Backlog · 45 of 54 items done
- [1.0](https://github.com/bobmatnyc/trusty-tools/milestone/135) · TBD · 75 of 75 items done
- [1.1](https://github.com/bobmatnyc/trusty-tools/milestone/140) · TBD · 15 of 17 items done
- [0.35.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/149) · TBD · 5 of 5 items done
- [0.36.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/151) · TBD · 5 of 5 items done
- [0.36.0](https://github.com/bobmatnyc/trusty-tools/milestone/156) · TBD · 2 of 2 items done

### trusty-review

Open milestones:

- [0.38.0 · feature](https://github.com/bobmatnyc/trusty-tools/milestone/128) · 2026-10-16 · 4 of 4 items done
- [0.38.3 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/143) · TBD · 3 of 3 items done
- [0.44.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/192) · TBD · 0 of 2 items done

### trusty-search

Open milestones:

- [0.56.0 · feature](https://github.com/bobmatnyc/trusty-tools/milestone/134) · 2026-10-15 · 3 of 3 items done
- [Backlog · search](https://github.com/bobmatnyc/trusty-tools/milestone/58) · Backlog · 203 of 238 items done
- [0.57.0 · feature](https://github.com/bobmatnyc/trusty-tools/milestone/136) · TBD · 2 of 2 items done
- [0.57.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/141) · TBD · 8 of 8 items done
- [0.57.3 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/142) · TBD · 7 of 7 items done
- [0.61.1 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/153) · TBD · 2 of 2 items done
- [1.2.3 · bugfix](https://github.com/bobmatnyc/trusty-tools/milestone/186) · TBD · 4 of 12 items done

### Across the workspace

Open milestones:

- [Issue management](https://github.com/bobmatnyc/trusty-tools/milestone/94) · 2026-11-06 · 30 of 32 items done
- [Backlog · analyze/review](https://github.com/bobmatnyc/trusty-tools/milestone/74) · Backlog · 66 of 75 items done
- [Backlog · optimize](https://github.com/bobmatnyc/trusty-tools/milestone/121) · Backlog · 32 of 33 items done
- [channels](https://github.com/bobmatnyc/trusty-tools/milestone/148) · TBD · 53 of 53 items done
- [Parked](https://github.com/bobmatnyc/trusty-tools/milestone/160) · TBD · 65 of 65 items done
- [Backlog · common](https://github.com/bobmatnyc/trusty-tools/milestone/162) · Backlog · 16 of 20 items done
- [Backlog · secrets](https://github.com/bobmatnyc/trusty-tools/milestone/163) · Backlog · 33 of 49 items done
- [Backlog · channels](https://github.com/bobmatnyc/trusty-tools/milestone/164) · Backlog · 4 of 7 items done
- [Backlog · okf](https://github.com/bobmatnyc/trusty-tools/milestone/173) · Backlog · 1 of 2 items done
- [Backlog · gworkspace](https://github.com/bobmatnyc/trusty-tools/milestone/174) · Backlog · 1 of 1 items done
- [Backlog · summarizer](https://github.com/bobmatnyc/trusty-tools/milestone/177) · Backlog · 6 of 21 items done
- [Backlog · browser](https://github.com/bobmatnyc/trusty-tools/milestone/178) · Backlog · 20 of 41 items done
- [Backlog · architect](https://github.com/bobmatnyc/trusty-tools/milestone/179) · Backlog · 24 of 38 items done
- [Backlog · websearch](https://github.com/bobmatnyc/trusty-tools/milestone/181) · Backlog · 1 of 1 items done
- [Architect 1.0](https://github.com/bobmatnyc/trusty-tools/milestone/193) · TBD · 1 of 16 items done

<!-- END GENERATED: roadmap -->

## Also on the roadmap

These initiatives each belong to a release in the plan above. They are
tracked here in more detail because they change what trusty-mpm and the
console do. States use the issue-lifecycle vocabulary: not started,
in-progress, merged.

### Instructional content outside the binary (release 1)

Epic [#8378](https://github.com/bobmatnyc/trusty-tools/issues/8378) tracks
agents, skills, PM instructions and output styles with their own versions
and releases, apart from any binary release. The content moves to the
workspace-root `content/` tree
([ADR-0064](../adr/0064-instructional-content-tracked-separately-from-code.md)).
"Content fully extracted" is part of trusty-mpm 1.8.0: every phase below is
done before that release.

| Order | Phase | Issue | State |
|---|---|---|---|
| 1 | PR-A: content-release workflow and seed `content-v0.1.0` | [#8800](https://github.com/bobmatnyc/trusty-tools/pull/8800) | merged |
| 2 | PHASE_3: content resolver, `tm content` commands | [#8389](https://github.com/bobmatnyc/trusty-tools/issues/8389) | in-progress; PR-C [#8982](https://github.com/bobmatnyc/trusty-tools/pull/8982) merged |
| 3 | PHASE_2: manifest, content version, schema major | [#8388](https://github.com/bobmatnyc/trusty-tools/issues/8388) | merged |
| 4 | PHASE_1: per-crate move-and-drop, five PRs | [#8387](https://github.com/bobmatnyc/trusty-tools/issues/8387) | in-progress; first PR [#9011](https://github.com/bobmatnyc/trusty-tools/issues/9011) (trusty-agents-common) in progress |
| 5 | Republish wave | tracked under #8387 | not started |
| 6 | PHASE_4: trusty-code's own asset tree | [#8390](https://github.com/bobmatnyc/trusty-tools/issues/8390) | not started |

### trusty-secrets (release 2)

Epic [#7517](https://github.com/bobmatnyc/trusty-tools/issues/7517) becomes
`trusty-secrets` 0.1.0: a standalone crate like trusty-memory, with its own
releases, published on crates.io as a public crate. trusty-mpm (`tm secrets`)
and the console secrets page use it; neither contains it. macOS Keychain comes
first; 1Password, Keeper and others are added one per PR. Specs:
[PRD-SECRETS-01](../prd/PRD-SECRETS-01-console-secrets.md) and
[DOC-74](../specs/DOC-74-secrets-integration.md); both still describe the
service as hosted by the tm daemon and will be updated for the standalone
crate.

Implementation starts after the search dashboard work: #9027, #9028, #9029
and the #9030 backend routes. Those are now merged.

| Slice | Scope | State |
|---|---|---|
| S0 | PRD-SECRETS-01 and the DOC-74 amendment | in-progress |
| S1 | `trusty-secrets` crate (standalone, published) with the Keychain backend | not started |
| S2 | trusty-secrets on-demand socket serving `secrets.*`; tm daemon as client | not started |
| S3a | Console bridge and hardening | not started |
| S3b | Tailnet identity gate; also fixes [#9035](https://github.com/bobmatnyc/trusty-tools/issues/9035) | not started |
| S4 | Console `/tools/secrets` UI with the per-key agent toggle ("Denied to agents", an opt-out since #10386) | not started |
| S5 | Agent and skill text | not started |
| S6+ | Integrations, one per PR: 1Password, Keeper, Vercel push, GitHub Actions push, Doppler, AWS Secrets Manager | not started |
| S7 | `tm secrets exec --dotenv` | not started |
| S8 | Exec-granted `secrets.resolve` | not started |
| S9 | Rust client | not started |
| S10 | `tm secrets resolve <key>` command; no published Python or npm package (#9072) | not started |

### Kani proof layer (testing model) (release 7, trusty-mpm 2.4.0)

Tracked in [#13954](https://github.com/bobmatnyc/trusty-tools/issues/13954),
milestone trusty-mpm 2.4.0. Kani is a model checker for Rust: it proves a
property for every input within the harness's stated bounds and assumptions,
instead of the inputs a test picks. The first target is `DgVerdict::validate`
in trusty-delegation-guard. A proof replaces a unit test, or narrows
mutation-testing scope, only when the proof shows the same coverage. Proofs
run on the Linux build host, on demand, and not in CI.

| Phase | Scope | State |
|---|---|---|
| 1 | Proof of `DgVerdict::validate` and the on-demand runner | in progress |

### Claude Code mods (release 7, trusty-mpm 2.4.0)

Part of release 7 in the plan, after the architect (2.0.0) and
releases 2.2.0 and 2.3.0. Tracked in
[#13824](https://github.com/bobmatnyc/trusty-tools/issues/13824). Claude Code 2.1.287 adds mods: plugin code that runs inside the
session, sees each tool call and turn as it happens, and can draw a band or
pane. trusty-mpm would use a mod to watch sessions without reading the tmux
screen, to send what it sees to the event bus, to show build slots and
architect messages inside the session, and to add a second, fail-closed layer
to pm-guard. Proposal: [DOC-78](../specs/DOC-78-claude-code-mods-integration.md)
(draft). The open pm-guard bypass by user-installed mods is
[#9057](https://github.com/bobmatnyc/trusty-tools/issues/9057).

| Phase | Scope | State |
|---|---|---|
| 0–1 | Version gate at 2.1.287; observe-only event mod, replacing capture-pane scraping | not started |
| 2–3 | In-session band, toasts and `/tm` commands; additive pm-guard layer | not started |

### trusty-markdown

The document-to-Markdown converter has its own page:
[trusty-markdown roadmap](trusty-markdown.md).
