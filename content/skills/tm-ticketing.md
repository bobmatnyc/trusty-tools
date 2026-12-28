---
name: tm-ticketing
description: The single authority on issues — whether one should exist, deduplication disposition, title/body style, labels, milestones, lifecycle comments, attribution, and the project-root TICKETING.md that overrides these defaults
user-invocable: true
metadata:
  version: "2.6.0"
category: pm-workflow
tags: [tickets, issues, promotion-gate, deduplication, labels, pm-required]
effort: medium
---

# tm-ticketing — Issue Policy

<!-- #5202: this skill owns the ISSUE. It owns no git operation and no PR
     mutation, including PR title and body. The delivery chain that wraps it is
     `tm-workflow`. -->

The PM never calls ticketing tools directly — always delegate to the `ticketing`
agent (P6 / CB#6). This skill is what the PM reads before deciding to file,
comment on, or close anything.

## Scope

Yours: whether an issue should exist, search and dedup, issue title and body,
labels, assignee, milestone, comments, state, parent/child links.

Not yours: any git operation, and **any PR mutation — including the PR title and
body**. Those are the `version-control` agent's, delegated by the PM. Ticketing
supplies the canonical issue context that goes *into* the PR body; version
control writes it. The full boundary and the handoff sequence are stated once, in
`tm-workflow`.

For session-local task tracking that is not a formal ticket, use
`tm memory task add` / `list` / `complete` directly. These are in-session
TODOs, not a ticketing system.

## Backends

The `ticketing` agent is granted the full tool set, so `gh` is available to it
whichever backend a project uses. Its priority order:

1. `mcp__mcp-ticketer__*` MCP tools, when configured.
2. GitHub Issues via `gh issue …` (or `mcp__github__*`) when the project's
   tracker is GitHub — the common case.
3. `aitrackdown` CLI when neither is available.

Route **every** Issue API operation to `ticketing`, whichever backend applies.

## The Standard of Record — `TICKETING.md`

🔴 **Everything else in this skill is a DEFAULT.** A project states its own
ticketing standard in a `TICKETING.md` at its root, and that file wins (owner
ruling 2026-09-22). The `ticketing` agent reads it before any create, label,
comment, or transition, in **every** tracker — GitHub, mcp-ticketer,
aitrackdown, or one added later — and generates it from the skeleton in
`references/ticketing-md-skeleton.md` when it is absent. It governs BEHAVIOUR as
well as taxonomy.

**Resolution order**, highest first:

1. **Repo-root `TICKETING.md`**, discovered by walking upward from the session's
   project directory and stopping at the git toplevel — the same walk
   `issue-state.yaml` gets (`commands/issue/config.rs::discover_upward`). A
   sibling repository's file is never this repository's standard.
2. **The `agents.ticketing` block** in `~/.trusty-tools/trusty-mpm/config.yaml`,
   which `tm issue standard` prints. It is per-machine, so it never outranks a
   file the project committed and reviewed.
3. **This skill's defaults** — this file's rules, and the reference files
   "Where Each Task Lives" names.

🔴 **Two things no tier changes**, and `tm issue standard` prints both:

- **The PR issue-link keyword stays `Refs #N`.** A merge must not auto-close an
  issue nobody has verified live. The one-off `Closes` is the deliberate
  `tm pr open --closes` flag, chosen per PR, never a project-wide setting.
- **`trusty-mpm` stays a component label, never a lifecycle one.** Which
  session, harness, or agent surfaced a finding is not a labeling axis under any
  name, so no file may promote it to one.

A `TICKETING.md` that sets either is honoured on everything else and refused on
those two, with the field named — the same refusal the config block gets.

## Where Each Task Lives

This file holds the rules every ticketing task needs. Everything else sits in
one file per task under `references/`, beside this file. Read the file your task
needs, and only that file. A pointer elsewhere that names a section of
`tm-ticketing` resolves here: find the section name in the middle column.

| Task | Sections | File |
|---|---|---|
| Apply the defaults a silent `TICKETING.md` leaves in force | "Default standard — the taxonomy", "Default behaviour" | [references/default-standard.md](references/default-standard.md) |
| Generate a missing `TICKETING.md` | "Generating `TICKETING.md`" — the skeleton | [references/ticketing-md-skeleton.md](references/ticketing-md-skeleton.md) |
| Create an epic tracker or phase issue, or link its research | "Trackers and phase issues", "Research goes in committed docs, never in issues" | [references/epics-and-research.md](references/epics-and-research.md) |
| Decide whether a follow-up becomes an issue; run a staleness sweep; check coverage | "Follow-ups — the sprawl control", "Staleness", "Scale rules" | [references/followups-staleness-scale.md](references/followups-staleness-scale.md) |
| Decide whether a finding becomes an issue at all | "Ticket-Promotion Gate": "Search first, then choose a disposition", promotion criteria, confidence state, sizing | [references/promotion-gate.md](references/promotion-gate.md) |
| Write an issue title and body | "What a Ticket Says", "Symptom Titles and Area Labels" | [references/ticket-content.md](references/ticket-content.md) |
| Apply type, component and priority labels; waive a component label; seed labels | "Labels" | [references/labels.md](references/labels.md) |
| Choose and set the milestone and the project; check a filing | "Choosing the Milestone and the Project (issues)", "Projects", "#7952" | [references/milestones-and-projects.md](references/milestones-and-projects.md) |
| Set or read parent/child and blocked-by links; close a parent | "Relationships (native, never prose)", "On closing a parent", "Epics and phases" | [references/relationships.md](references/relationships.md) |
| Claim, transition, comment on or close an issue; sign it | "Lifecycle — open → in-progress → coded → merged → tested → closed", "The close bar", "Attribution on Issues and Comments" | [references/lifecycle.md](references/lifecycle.md) |
| Run `/tm-ticket`; route research docs with ticket context | "`/tm-ticket` Subcommands", "Documentation Routing With Ticket Context" | [references/commands-and-routing.md](references/commands-and-routing.md) |
| Open these files from an agent with no `Skill` tool | the Read path | [references/README.md](references/README.md) |

## Ask Before Creating

If the user references a ticket or issue and no matching one is found, ticketing
MUST NOT auto-create. Ask: "I didn't find an existing issue for [topic]. Create
one, or did you mean a different one?" Auto-create only on an explicit "create a
ticket/issue for X."

## Clickable References — the Link Shapes

Moved out of the instruction package by #7423, which keeps the rule itself:
every reference to an issue, PR, ticket, or commit renders as a clickable
markdown link, never a bare number, in every artifact you author.

- Issues and PRs: `[#4318](https://github.com/<owner>/<repo>/issues/4318)`.
  GitHub resolves the `/issues/` form to a PR, so one shape covers both.
- Commits: `[d027ef1](https://github.com/<owner>/<repo>/commit/d027ef1)`. A bare
  short SHA is acceptable only inside a table of many.
- Tickets in another tracker: link to that tracker's issue URL.

## Issue ownership

🔴 **Never start, resume, claim or push work on an issue that another person or
session owns.** This section is the one statement of the rule. Other files
point here.

**When.** Check before you dispatch, claim, start or resume. Check again
directly before each push and before you open a PR. Check the issues that the
work implements or closes, not every issue it mentions.

**Who runs it.** For the PM, `ticketing` runs the whole check. An agent that
starts or pushes work runs the whole check itself. Reading an issue changes
nothing, so every role may do it.

**What to check.** Run the command. It is read-only and applies this section:

```bash
tm issue owner N          # exit code: free 0, mine 10, owned 11, unclear 12; --json
```

`tm pr open` runs the same check for every issue the PR body links with `Refs` or a
closing keyword, anywhere outside a code block. A body that links none is checked by
the numbers in the title (`#N`) and the head branch (`fix/N-slug`). It opens nothing
when an issue is owned or unclear, or when no issue is named; only a PR whose files
are all under `.trusty-mpm/sessions/` needs none. No push runs the check: do it
before each push yourself.

Any other exit code is not an answer: the answer is "unclear". The command counts
a branch or worktree as yours only if a `tm` marker names your session, or if you
claimed the issue and run the command in that worktree. A comment line that starts
with "claimed", "withdrawn" or "handed off" and does not have the fixed form below
makes the answer "unclear"; the refusal prints the line that settles it, and where
to put it. The command does not read owner rulings, and it cannot tell that a claim is stale or that an assignee changed.
Check those yourself.

If your `tm` has no such command, run the whole list by hand. Replace `N` with
the issue number.

```bash
gh issue view N --json state,assignees,comments
gh pr list --state open --search "N" --limit 100 --json number,title,headRefName,author
git ls-remote --heads origin '*N*'
git branch --list '*N*'
git worktree list
git log --all --not --remotes --oneline --grep '#N'
```

The last command finds commits that name the issue and are on no remote,
whatever the branch is called, also on a detached worktree;
`git branch --contains <sha>` names the branch. Skip hits where `N` is only part
of a longer number, and PRs and commits that only mention the issue: one that is
work for it has `#N` in its title or a `Refs` or closing line for it. Skip
branches and worktrees whose PR is merged
(`gh pr list --state merged --head <branch> --json headRefOid`), unless the branch
has newer commits than the merged head. A command that fails, or output you
cannot read, makes the answer "unclear". Empty output with exit code 0 is an
answer. On another tracker, read its assignee and comments in
the same way.

**Your id.** The short id is the first 8 characters of the session id:

```bash
echo "${TM_MANAGED_SESSION_ID:-$CLAUDE_CODE_SESSION_ID}" | cut -c1-8
```

A dispatched agent works for the session that dispatched it and uses that
session's id. With no id, do not claim; report it.

**Who owns the issue.** Another owner is a different GitHub login, or a
different session on the same login. A shared login does not prove that the work
is yours: the claim text decides. A session name does not prove it either, because
names repeat across machines and change: the short id decides. Take the first
line that applies:

1. The newest valid claim, handoff or owner ruling in the comments names the
   owner. An assignee who is neither this owner nor the owner before it makes the
   answer "unclear".
2. The assignee is another login: that person owns it.
3. An open PR, an unmerged branch, a worktree or an in-progress state exists for
   the issue: "unclear". Work that your dispatch lists as its own, or that an
   ended claim left, does not count.
4. None of these: the issue is free, also when it is assigned to your own login.
   A `ws/<session>` label is not a claim.

If line 1 names your session, but the issue has an open PR, a branch or a worktree
that neither your session nor a previous owner made, the answer is also
"unclear".

A claim is valid if the issue had no other owner by lines 1 and 2 when it was
posted. An in-progress state is not an owner. A claim without an id is valid too;
one with your session name and no id, or an id that is not yours, makes the
answer "unclear". A claim, handoff or ruling ends when the session it names as
owner withdraws or hands off, when a later ruling names another owner, or when it
is stale. It does not come back.

**Result.**

- **Free:** claim it, then start. **Mine:** go on.
- **Owned by another, or unclear:** start nothing and push nothing. Keep existing
  work committed locally. Report what you found to the person or session that
  gave you the task. Never take over silently, unassign or relabel.

**Confirmation.** The person or session that gave you the task can settle two
unclear cases by confirming that the work is their own: an in-progress state with
no claim, and a claim or handoff with your session name but no id or an earlier
id. The latter is then yours, not another owner's. Record the confirmation as a
new claim, as its own comment, before the work goes on:

`Claimed by session <name> (id <short id>), <YYYY-MM-DD> — confirmed by <who>: <what is in flight>.`

Only this wording confirms; the word "confirmed" elsewhere does not. No confirmation
covers an issue that another login is assigned to, has claimed or has an open PR
for, or that a comment gives to a session with another name, unless that session's
claim has ended.

**Claim line.** Post it as its own comment:

`Claimed by session <name> (id <short id>), <YYYY-MM-DD> — <what is in flight>.`

`tm issue transition N status:in-progress --note "<what is in flight>"` does the
claim step on an issue without one: it checks, posts this line, reads again and
only then sets the state. It changes nothing when the answer is owned or unclear.
If the second read or the state change fails, it withdraws the claim it posted, exits
1 and says what is on the issue. It posts no withdrawal when another claim of the
session is on the issue, because a withdrawal ends that one too. If only a later step fails, the state and the claim
stay. A note with a line that reads as an ownership line or a confirmation is
refused. A `tm` without `tm issue owner` does none of this; do the step by hand.

By hand, read the comments again before you set the in-progress state. If two
sessions claimed at the same time, the earlier claim in the comment list is the
valid one. The later session withdraws, leaves the state alone and stops.

**Withdrawal line.** `Withdrawn by session <name> (id <short id>), <YYYY-MM-DD>.`
An owner who gives the issue up posts it too, and removes their own assignment.
The state goes back to open only when no valid claim or handoff remains.

**Handoff line.** The current owner writes it:

`Handed off by session <name> (id <short id>) to session <name> (id <short id>), <YYYY-MM-DD>.`

It moves the issue, with the previous owner's branches, PRs and worktrees for it,
to the named session only. That session needs no new claim. A ruling of the
repository owner, recorded on the issue, moves ownership in the same way. A
review or comment that was asked for is allowed and moves nothing.

A handoff or withdrawal is valid only if the session that gives the issue up is
the current owner: it has the short id from the owner's claim, handoff or ruling. If
the claim has no id, the session name must match instead. A withdrawal or handoff in
the owner's name from another login than the one that posted the claim or the handoff
makes the answer "unclear", never "free", because the id is public. Any other handoff
or withdrawal changes nothing.

**Stale claim.** A claim is stale only when both are true: the named session is
gone, AND nothing that refers to the issue (branch push, PR, comment) has moved
since the claim. A session on a machine you cannot see is not proven gone. In
doubt, leave the claim and report it. A claim that replaces a stale one names it
and says how both were checked.

**Dispatch.** A brief for issue work gives the session name, the short id, and
each branch and worktree that the session already made for the issue. Otherwise
the agent reads them as another owner's.

**What this cannot prove.** On a shared login nobody can prove who wrote a
comment: the name and the id are only what the writer typed. Local branches and
worktrees on another machine are not visible. Local commits with the number in
neither the message nor the branch name are not found. PR search can miss a PR
that was just opened.

## Every issue: acceptance criteria

**Acceptance criteria.** Every bug, feature, task and epic issue states one to
four testable acceptance criteria, each a check that can fail for a named
reason; an epic states them on its phase issues. They set the good-enough bar:
the issue closes when each criterion has evidence. Anything beyond the bar
becomes a follow-up issue filed at close, with its own criteria and the
`stretch` label; it never widens this issue's scope. The closing note lists
every criterion with its evidence, plus the follow-up issue numbers or "none".

An agent-filed body writes them as a labelled `Acceptance criteria:` list with
no heading; the issue templates use an `## Acceptance criteria` heading.
`tm issue audit` warns when neither is present. Writing good criteria:
`tm-epic`, "Writing acceptance criteria".

## Every issue: milestone, relationships, state

<!-- rule:tm-ticketing/every-issue-milestone-relationships-state -->
🔴 **Every issue you file or touch carries three things: a milestone, its
relationships, and its current state.** This section is the one statement of
the rule (owner rule 2026-10-19, #10045). Other skills and agents point here
and never restate it.

**Milestone.** Set one on every issue you file, and on every issue you touch
that has none. Pick it by the rule in "Choosing the Milestone and the Project
(issues)".

<!-- rule:tm-ticketing/propose-a-milestone-set -->
**No usable milestone set.** When the repository has no open milestone that
rule can pick, propose a set to the PM: each milestone's name and the scope it
holds. Never leave the milestone unset without a proposal: file the issue, post
`no-milestone: proposed <names> to the PM` on it, and put the proposal in your
report. Create the milestones only when the PM says to.

**Relationships.** Record each one that exists, natively, as "Relationships
(native, never prose)" describes:

- parent and sub-issues;
- blocked-by and blocking;
- the linked PR — its `Refs #N`, which `version-control` writes, and the PR
  link in your In PR transition comment.

A standalone issue has none. Set no link and post no comment saying so.

**State.** State is two values, moved in step: the `Status` field on the
tracking project (Project #45 in trusty-tools — `TICKETING.md` names the
project and maps each Status to its label) and the matching `status:*` label.
Move both in the same pass at every transition: filing, claim, PR open, merge,
verification, close. A Status with no label in that map (Backlog, Ready for
Development, Published) carries no `status:*` label. A repository with no
project Status field tracks state by the label alone.

```bash
tm issue transition N status:coded                     # the label
gh project item-edit <project#> --owner <owner> \
  --url <issue-url> --field Status --value "In PR"     # the field (gh 2.98+)
gh issue view N --json milestone,projectItems,labels   # read both back
```

**Before you report, run this checklist on every issue you filed or touched:**

<!-- rule:tm-ticketing/status-and-label-name-one-stage -->
```
□ Milestone set — or `no-milestone:` posted and a proposal in the report
□ Parent, sub-issues, blocked-by, blocking and linked PR recorded natively, where they exist
□ Project Status and `status:*` label name the same stage
□ `tm issue audit <N>` run, its output pasted
□ Report states the issue's milestone, relationships and state, one line each issue:
  #5001 — milestone "Backlog · search/core"; sub-issue of #4990, blocked-by #4988; Status In Development / status:in-progress
```

## The Labels, Project, Milestone Standard

<!-- rule:tm-ticketing/labels-project-milestone-standard -->
🔴 **Every issue and every pull request carries the same four things: the
`ws/<session>` label, its component label(s), its project, and its milestone.**
One standard, two artifacts. This section is where it is stated; `ticketing.md`,
`version-control.md` and `tm-workflow` carry the `gh` mechanics and point back
here by name rather than restating it.

| | Issue | Pull request |
|---|---|---|
| `ws/<session>` label | the filing session's | the opening session's |
| Component label(s) | the crate the defect lives in, read off the file paths the finding cites | every crate the PR's own diff touches, read off `git diff --name-only <base>...<head>` |
| Project | chosen by crate/topic fit, or `default_project` | the project(s) of the issue its `Refs #N` names |
| Milestone | by the ordered rule in "Choosing the Milestone and the Project (issues)" | the milestone of the issue its `Refs #N` names |
| Type / priority label | yes — "Labels" | no; a PR's type is its title's conventional-commit prefix |
| Relationships | native sub-issue and blocked-by — "Relationships (native, never prose)" | none; a PR's relationship IS its `Refs #N` |

Neither half of a PR's derived metadata is typed by anyone. `tm pr open`
computes both — the component labels from the diff, the project and milestone
from the `Refs` issue — and applies them in one `gh pr edit` after the PR
exists. A PR whose body carries no `Refs #N` gets no project and no milestone,
and the command prints one line saying so; a PR no workspace crate owns
(docs-only, CI-only) gets no component label and prints the same kind of line.
Both are the correct outcome, not a gap to fill by guessing.

🟡 **`trusty-mpm` means different things on the two artifacts, and this is the
one place that difference is stated.** On an issue it is a component label like
any other, applying only when the code at fault sits under `crates/trusty-mpm/`.
On a pull request it is the convention label every `tm pr open` attaches, which
is what marks a PR as a trusty-mpm session's. A PR therefore carries
`trusty-mpm` plus whatever component labels its diff earns, and those can be
disjoint.

## Other Trackers — JIRA and Linear (unverified)

<!-- rule:tm-ticketing/other-tracker-tables-unverified -->
🟡 **Every row below is UNVERIFIED.** The standard above is implemented and
exercised on GitHub only. These tables map each concept to the tracker's likely
equivalent; none was checked against a live JIRA or Linear workspace. Confirm a
row against the real tracker before relying on it, and record the result here.

### JIRA (unverified)

| Concept | GitHub (as above) | JIRA equivalent | Verified |
|---|---|---|---|
| Type | `type:` label | Issue type | no |
| Component | `area:` label | Component | no |
| Session | `ws/<session>` label | Label | no |
| Milestone | Milestone | Fix version | no |
| Project | Project | JIRA project or board | no |
| Parent / child | Native sub-issue | Epic link or parent issue | no |
| Blocked-by | Native blocked-by | "is blocked by" issue link | no |
| Status | Project Status plus `status:*` label | Workflow status | no |

### Linear (unverified)

| Concept | GitHub (as above) | Linear equivalent | Verified |
|---|---|---|---|
| Type | `type:` label | Label | no |
| Component | `area:` label | Label (in a label group) | no |
| Session | `ws/<session>` label | Label | no |
| Milestone | Milestone | Project milestone | no |
| Project | Project | Project | no |
| Parent / child | Native sub-issue | Sub-issue | no |
| Blocked-by | Native blocked-by | "Blocked by" relation | no |
| Status | Project Status plus `status:*` label | Workflow state | no |

## Related Skills

- `tm-workflow` — the delivery chain this issue lifecycle sits inside, and the ticketing/version-control boundary
- `tm-circuit-breaker` — CB#6 enforcement detail
- `tm-delegation-patterns` — where ticketing fits in the broader agent matrix
- `tm-bug-reporting` — the MCP-native path for daemon-captured errors
