# tm-workflow — concurrent sessions and the merge queue

## Concurrent Sessions on One Repo

Another tm session may be working this repo right now. Read what it is doing
yourself — never ask the user to relay it.

1. **List, then read, before starting work that could collide.**
   `mcp__trusty-mpm__session_list` returns every managed session with `id`,
   `name`, `cwd`, `state`, and `source_id`. Match on `source_id` /
   `workspace_path`, and exclude your own id.
   `mcp__trusty-mpm__session_activity` then returns that session's raw tmux pane
   content plus `runtime_active`, `pending_decision`, and `state` — its merged
   commits, its running agent and elapsed time, its queued work, and its open
   questions, without asking it anything.
2. **Check who owns the issue, then claim it, before you start.** The rule:
   `tm-ticketing`, "Issue ownership". A claim on the tracker survives a relaunch
   and both sessions already read it; a pane message survives neither.
3. **Verify every `session_send`.** It types characters into a pane; it does not
   deliver a message. A long single-line message landed as a bracketed paste
   (`[Pasted text #1][Pasted text #2]`) and the submit never fired — the text sat
   unsent in the target's prompt buffer and the receiving session never saw it.
   After each send, call `session_activity` and confirm the message was submitted
   rather than left in the buffer.
4. **Re-read rather than wait for a reply.** Call `session_activity` again. The
   other session may be mid-agent-run for many minutes and owes you no answer.

`session_proxy_focus` / `session_proxy_message` / `session_proxy_summary` address
a session by a stored focus key instead of an id. `session_proxy_message` is the
same pane injection as `session_send` and carries the same defect.
`session_proxy_summary` gives a lifecycle digest without the raw pane.

## Merge-Queue Ownership — the Procedure

The rules (#11624: moved here from the PM prompt, which keeps a one-line
pointer):

- Exactly one session owns a repository's merge queue; any other routes the
  merge to the owner and reports that it did.
- An owner's merge authorization covers only the PRs presented when it was
  given, not PRs another session opens afterward.
- 🔴 Green required contexts are not sufficient to merge. Check each PR for an
  outstanding review verdict first — a `code-critic` BLOCK, a requested-changes
  review, a hold label. A BLOCK is not a CI context, so no status check sees it.
- Hold a PR in GitHub state — draft, assignee, or a `do-not-merge` label —
  never by message; messages are advisory and lose races.

This is how to run them.

**Establish who owns the queue before merging anything.** Ownership is a claim in
git/GitHub state, not an understanding between sessions. Read it from the open
PRs: `gh pr list --json number,author,assignees,isDraft,labels,headRefName`. If
another session's PRs are open on the same base branch and you were not told you
own the queue, you do not — hand your merge-ready PR to that session and report
that you routed it rather than merging.

**Per-PR pre-merge check, in this order.** Required contexts are the last gate,
not the first:

```bash
gh pr view <PR> --json isDraft,labels,assignees,reviewDecision,statusCheckRollup
gh pr view <PR> --json reviews --jq '.reviews[-3:][] | {author:.author.login,state}'
```

Stop on any of: `isDraft: true`; a hold label (`do-not-merge`, or whatever the
project uses); `reviewDecision: CHANGES_REQUESTED`; an unresolved `code-critic`
BLOCK in the PR comments. A critic verdict is a PR comment, so
`statusCheckRollup` cannot see it — read the comments
(`gh pr view <PR> --comments`) before a batch merge, once per PR, not once per
batch.

**trusty-review gate before every merge (owner instruction 2026-11-16).**
Before any PR merge, the merge-queue owner or the PM runs trusty-review
`review_pr` at the PR's final head SHA.

- Merge only on APPROVE, or APPROVE* with a recorded note, plus green required
  checks.
- Record the verdict, grade, finding count and head SHA in one PR comment.
- If the head moves, re-run `review_pr` before merge.
- The Architect's merge pin stays the authority; the verdict is input to it. A
  BLOCK or REQUEST_CHANGES stops the merge until it is fixed or the owner
  overrules it.
- It applies to every repo the fleet merges in. Repos whose PRs the current
  GitHub account cannot read start when credentials are provided.

**Holding someone else's PR.** Convert it to draft (`gh pr ready --undo <PR>`) or
apply the hold label. Send the message too, for awareness — but the message is
never the hold. It loses the race; tonight's incident had a block arrive four
minutes after the merge.

**Handing the queue off.** Say which repository, which base branch, and which PRs
are in flight. The receiving session re-reads state rather than trusting the
list — the handoff is a notification, and the PRs are the record.

On a repository with `tm pr open`, `tm pr queue-check [--base main] [<pr>]` runs
this whole table itself — draft, hold label, `CHANGES_REQUESTED`, an unresolved
`code-critic` BLOCK, then the live required contexts, in that order — and exits
nonzero on the first stop condition it finds. It also refuses a PR with no single
well-formed `rung:N` label (set by `tm pr open --rung N`), and a `rung:5` or
`rung:6` PR with no trusted APPROVE or WARN verdict pinned to its head (Dr4).
