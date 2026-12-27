//! `tm pr` — deterministic pull-request open and merge-queue gates.
//!
//! Why: `version-control` opens every PR by hand-assembling `gh pr create`,
//! and re-derives four separate judgments each time — is the nine-field body
//! complete, is the attribution footer exact, were the shipped labels and
//! assignee attached, does this diff owe a changelog fragment. Each of those
//! is a mechanical check the agent currently performs from prose in
//! `tm-workflow.md`. The same is true before a merge: the merge-queue
//! procedure is a fixed decision table read out of three `gh` calls.
//! Neither needs a model.
//! What: [`PrCmd`] — `open` (validate, then spawn `gh pr create`), `merge`
//! (re-validate, then squash-merge from that body), and `queue-check` (one
//! verdict line per open PR on a base branch).
//! Test: `cli_parses_pr_*` in `tests.rs`; the semantics live in
//! `commands::pr`.

use std::path::PathBuf;

/// Verbs for the `tm pr` command group.
///
/// Why: the verbs share a `gh` seam and the repo's PR conventions but have
/// disjoint flag sets, so a sub-subcommand enum keeps each parseable on its
/// own and keeps `Command` under the 500-SLOC production cap.
/// What: `BatchBuild` (the local branch of a merge batch), `Open` (pre-flight
/// checks then `gh pr create`), `Merge` (re-validate
/// the body, then `gh pr merge --squash` from it), and `QueueCheck`
/// (merge-queue stop-condition evaluation).
/// Test: `cli_parses_pr_open`, `cli_parses_pr_merge`,
/// `cli_parses_pr_queue_check` in `tests.rs`.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum PrCmd {
    /// Validate a PR body against the nine-field contract, then open the PR.
    Open(PrOpenArgs),
    /// Squash-merge a PR with its validated body as the commit message.
    #[command(long_about = MERGE_LONG_ABOUT)]
    Merge(PrMergeArgs),
    /// Report, per open PR on a base branch, whether it is mergeable.
    #[command(long_about = QUEUE_CHECK_LONG_ABOUT)]
    QueueCheck(PrQueueCheckArgs),
    /// Create the local branch of a merge batch from a live `queue-check` selection.
    #[command(long_about = BATCH_BUILD_LONG_ABOUT)]
    BatchBuild(PrBatchBuildArgs),
    /// Reclaim everything a merged PR made obsolete: branches, worktrees, claims.
    #[command(long_about = CLEANUP_LONG_ABOUT)]
    Cleanup(PrCleanupArgs),
    /// Track a PR's required checks; the daemon wakes the owner on a CI change.
    Watch(PrWatchArgs),
}

/// `tm pr watch` (#11673).
///
/// Why: the daemon's PR watch reads a table of tracked PRs; these verbs are
/// how a PM adds, lists and drops its rows.
/// What: `add <pr>` (records the head, base, required contexts and owner),
/// `ls`, `rm <pr>`.
/// Test: `cli_parses_pr_watch`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrWatchArgs {
    #[command(subcommand)]
    pub(crate) cmd: PrWatchCmd,
}

/// The `tm pr watch` verbs.
#[derive(Debug, clap::Subcommand)]
pub(crate) enum PrWatchCmd {
    /// Track a PR: one wake per CI transition on its required checks.
    Add(PrWatchAddArgs),
    /// List the tracked PRs.
    Ls(PrWatchLsArgs),
    /// Stop tracking a PR.
    Rm(PrWatchRmArgs),
}

/// Flags for `tm pr watch add`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrWatchAddArgs {
    /// PR number.
    pub(crate) pr: u64,

    /// `owner/repo` (defaults to the cwd's git remote).
    #[arg(long)]
    pub(crate) repo: Option<String>,

    /// The tmux session to wake (defaults to this pane's tmux session).
    #[arg(long)]
    pub(crate) owner: Option<String>,
}

/// Flags for `tm pr watch ls`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrWatchLsArgs {
    /// Emit the rows as JSON.
    #[arg(long)]
    pub(crate) json: bool,
}

/// Flags for `tm pr watch rm`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrWatchRmArgs {
    /// PR number.
    pub(crate) pr: u64,

    /// `owner/repo` (defaults to the cwd's git remote).
    #[arg(long)]
    pub(crate) repo: Option<String>,
}

/// `tm pr cleanup --help` text.
///
/// Why (#7275): this command deletes branches and worktrees, so the five steps
/// and the one refusal are what a caller must know before running it, and
/// `--help` is where they look.
/// Test: `cli_pr_cleanup_help_states_the_steps`.
const CLEANUP_LONG_ABOUT: &str = "\
Reclaim everything a merged pull request made obsolete.

Runs as the final step after merge confirmation, and refuses outright unless \
`gh pr view <n>` reports state MERGED. Five steps, one line of output each:

  pr             confirm the PR is MERGED
  remote-branch  delete origin/<head> when the remote still lists it
  worktree       end any session claim, then remove each worktree holding the head
  local-branch   delete the head branch and each `worktree-agent-*` at the head commit
  prune          `git worktree prune`, then `git fetch --prune origin`

Exits 0 only when every step succeeded; a step that could not do its job is a \
failure, never a warning. A worktree holding uncommitted or unpushed work is \
the one refusal — cleanup never passes `--force`, so it stops with a nonzero \
exit and leaves the work alone.

A merged PR makes its worktree's session claim obsolete, so cleanup ends that \
claim (record-only — it never kills a process it does not own) and proceeds.

--dry-run runs every read and prints the plan without issuing a single \
mutating command.";

/// `tm pr merge --help` text.
///
/// Why (#6808): the refusal conditions and the `--auto` semantics are the two
/// things a caller must know before running this, and `--help` is where they
/// look. Keeping them in one const keeps the enum readable.
/// What: what the command does, the five refusals, the BEHIND carve-out, and
/// what `--auto` defers to GitHub.
/// Test: `cli_pr_merge_help_states_the_refusals`.
const MERGE_LONG_ABOUT: &str = "\
Squash-merge a PR with its validated body as the landing commit message.

Reads the PR, re-validates its body with the same nine-field-and-footer check \
`tm pr open` runs, then merges with `--squash --delete-branch --subject \
\"<title> (#<n>)\" --body-file <tmp>`, so the validated body IS the squash \
commit message rather than a concatenation of the branch's raw commit messages.

Refuses with a one-line reason, exits non-zero, and calls no merge when:
  - the PR body fails that validation
  - the PR is a draft
  - the PR carries a `do-not-merge` label (any case)
  - the review decision is CHANGES_REQUESTED
  - the PR has merge conflicts — `mergeable` CONFLICTING or `mergeStateStatus`
    DIRTY (resolve them with `gh pr update-branch <n>`)
  - a code-critic BLOCK is pinned to the head commit and no later APPROVE or \
WARN is pinned to it, a BLOCK names no commit, or a BLOCK on an earlier commit \
has no later APPROVE or WARN (#10724)
  - the comments and reviews holding those verdicts cannot be read
  - the head commit changed between the PR read and the verdict read

A code-critic verdict is the line `## Verdict: <APPROVE|WARN|BLOCK>` in a PR \
comment or review by an OWNER, MEMBER or COLLABORATOR. A BLOCK is read in any \
case and decoration; APPROVE and WARN only in the plain form. A review is \
pinned to the commit it was submitted on; `, pinned to <sha>` on the verdict \
line overrides that and is the only pin a comment can carry. A push does not \
resolve a BLOCK. An APPROVE or WARN on an older head prints a warning that no \
verdict covers the current head.

Known limit: a raw `gh pr merge` bypasses every refusal above, the critic \
verdict included. Only `tm pr merge` enforces them.

A mergeStateStatus of BEHIND is NOT a refusal — a behind branch merges fine here. \
Every other mergeStateStatus — BLOCKED, UNSTABLE, HAS_HOOKS, UNKNOWN — and every \
reviewDecision other than CHANGES_REQUESTED are left to `gh pr merge` to accept or \
reject.

With --auto the merge is queued instead of performed, and GitHub applies the \
supplied subject and body when auto-merge fires. Under a merge queue GitHub \
ignores the supplied subject and body entirely; this repo has no merge queue.";

/// Flags for `tm pr open`.
///
/// Why: every field here replaces a judgment the agent otherwise makes from
/// prose — the body contract, the `Refs` vs `Closes` rule, the test-ladder
/// rung claimed, and whether the changelog gate applies.
/// What: the `gh pr create` inputs plus the four pre-flight switches.
/// Test: `cli_parses_pr_open`, `cli_rejects_pr_open_rung_out_of_range`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrOpenArgs {
    /// PR title.
    #[arg(long)]
    pub(crate) title: String,

    /// Path to the PR body (Markdown), checked against the nine-field contract.
    #[arg(long = "body-file")]
    pub(crate) body_file: PathBuf,

    /// Issue this PR references. Emits `Refs #N` unless `--closes` is given.
    #[arg(long)]
    pub(crate) issue: Option<u64>,

    /// Emit `Closes #N` instead of `Refs #N`. Fix PRs never auto-close.
    #[arg(long)]
    pub(crate) closes: bool,

    /// Test-ladder rung this PR claims (1-6).
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=6))]
    pub(crate) rung: Option<u8>,

    /// Base branch to open against.
    #[arg(long, default_value = "main")]
    pub(crate) base: String,

    /// Head branch to open FROM. Defaults to the checkout's current branch.
    ///
    /// Why (#7282): `gh pr create` infers the head from the checkout's current
    /// branch, so a caller that built its branch with git plumbing — the
    /// session-pause publisher does exactly that — had `gh` read `main` and
    /// abort with "you must first push the current branch to a remote, or use
    /// the --head flag". Naming the head makes the caller's checkout state
    /// irrelevant. A head that is NOT the checkout's own commit still requires
    /// `--docs-only`, because the changelog gate can diff only the checkout's
    /// HEAD; the rule is enforced in `commands::pr::open` against the resolved
    /// commit rather than the branch NAME, so a local branch pushed under a
    /// different remote name opens a source PR (#7747).
    #[arg(long)]
    pub(crate) head: Option<String>,

    /// Skip the changelog-fragment gate — docs-only / CI-only PRs may.
    #[arg(long = "docs-only")]
    pub(crate) docs_only: bool,

    /// Skip the nine-heading body contract; the footer and changelog gates
    /// still run.
    ///
    /// Why (#7615): the nine headings are THIS repo's PR-body standard, and
    /// `tm pr open` is used against projects whose `CLAUDE.md` names a
    /// different one. With no opt-out, such a project's PR fell back to a
    /// hand-assembled `gh pr create`, which skips the attribution-footer and
    /// changelog checks too — losing three gates to escape one.
    /// What: drops the missing/empty-heading half of the body report — all
    /// nine headings, the two #7336 disclosure fields included (#8467). The
    /// footer check, the `Refs`/`Closes` rule, the workstream label and the
    /// changelog fragment gate are unaffected.
    /// Test: `pr_7615_minimal_skips_the_heading_contract`,
    /// `pr_7615_minimal_still_enforces_the_footer_and_the_changelog`,
    /// `cli_parses_pr_open_minimal`.
    #[arg(long)]
    pub(crate) minimal: bool,

    /// Workstream label source. Defaults to `$TM_SESSION_NAME`, else tmux.
    #[arg(long)]
    pub(crate) session: Option<String>,

    /// `owner/repo` (defaults to the cwd's git remote).
    #[arg(long)]
    pub(crate) repo: Option<String>,

    /// Print the assembled `gh` argv and exit 0 without calling `gh`.
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,
}

/// Flags for `tm pr merge`.
///
/// Why (#6808): the merge needs only the PR number — the title and body come
/// from the PR itself, so nothing here can drift from what was reviewed. The
/// three switches cover the cases the merge-queue procedure actually names:
/// queue the merge rather than perform it, keep the remote branch, and target
/// a repo other than the cwd's.
/// What: the PR number plus `--auto`, `--no-delete-branch`, `--no-cleanup`,
/// `--allow-failing`, `--allow-no-checks`, `--allow-single-merge` (#12404) and
/// `--repo`.
/// Test: `cli_parses_pr_merge`, `cli_parses_pr_merge_allow_failing_8614`,
/// `pr_12404_the_override_merges_and_is_logged`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrMergeArgs {
    /// PR number to squash-merge.
    pub(crate) pr: u64,

    /// Arm GitHub auto-merge instead of merging now. Only this mode waits for a
    /// running (or not yet registered) required check; a direct merge refuses
    /// while any unwaived check is running (#8614).
    #[arg(long)]
    pub(crate) auto: bool,

    /// Keep the remote branch instead of deleting it at merge time. Also skips
    /// the post-merge local cleanup, which deletes branches (#8301).
    #[arg(long = "no-delete-branch")]
    pub(crate) no_delete_branch: bool,

    /// Skip the post-merge local worktree and branch cleanup; run
    /// `tm pr cleanup <n>` later instead (#8301).
    #[arg(long = "no-cleanup", visible_alias = "keep-worktree")]
    pub(crate) no_cleanup: bool,

    /// Merge over this failing or still-running check; exact name, repeatable.
    /// Never waives a check that branch protection or a repository ruleset
    /// requires. Each waiver is printed and heads the squash commit body
    /// (#8614).
    #[arg(long = "allow-failing", value_name = "CHECK")]
    pub(crate) allow_failing: Vec<String>,

    /// Merge although no check has registered on the PR and the base branch
    /// requires none — for a repo with no CI (#8614).
    #[arg(long = "allow-no-checks")]
    pub(crate) allow_no_checks: bool,

    /// Merge this PR alone although other reviewed PRs wait for the same
    /// branch. Skips the rollup check; the use is printed and heads the squash
    /// commit body (#12404).
    #[arg(long = "allow-single-merge")]
    pub(crate) allow_single_merge: bool,

    /// `owner/repo` (defaults to the cwd's git remote).
    #[arg(long)]
    pub(crate) repo: Option<String>,
}

/// `tm pr queue-check --help` text.
///
/// Why (#14240): the `--batch` input file is written by hand or by a script,
/// and `--help` is where its author looks.
/// Test: `cli_parses_pr_queue_check_batch`, `input_accepts_the_help_example`.
const QUEUE_CHECK_LONG_ABOUT: &str = r###"Report, per open PR on a base branch, whether it is mergeable.

With --batch <FILE>, choose the PRs of one merge batch instead: print the base sha, which PRs of the file enter, in which order and with which tree after each one, which of them carry a WARN, and one reason for each PR that does not. Run it inside a checkout of the repository; trial merges use a scratch directory. The command only reads: it writes nothing to GitHub or to the checkout.

The file is JSON, one entry per candidate PR:

  {"prs": [
    {"number": 101, "head": "1111111111111111111111111111111111111111"},
    {"number": 102, "head": "2222222222222222222222222222222222222222",
     "merge_after": 101, "no_open_high": true},
    {"number": 103, "head": "3333333333333333333333333333333333333333", "pair": 104},
    {"number": 104, "head": "4444444444444444444444444444444444444444", "pair": 103},
    {"number": 105, "head": "5555555555555555555555555555555555555555",
     "exclude": "owed check too late"}
  ]}

  number        the PR
  head          the full sha the scan passed; every fact must hold at this sha
  merge_after   optional: a PR that must be on the base branch or earlier in the batch
  pair          optional: a PR that must land together with this one; both entries say so
  no_open_high  optional: true states that no HIGH finding is open, which admits a WARN
  exclude       optional: a reason set by hand, one of: critic block, no scan, no D03, owed check too late, text conflict, local check failed, removed after failure

Order: merge_after first, then the lower PR number; a pair stands together at its lower number; PRs that change the test selector or gate scripts go last. A batch holds at most 8 PRs.

With --batch <FILE> --replay <FACTS>, choose the batch of a past round again: the facts come from the file FACTS, the commits from this checkout, and nothing is read from GitHub or fetched. The first line of the text and `mode` in --json say `replay`, or `live` without --replay. Never build from a replay. FACTS is JSON and holds every PR of the batch file:

  {"base_sha": {"value": "9999999999999999999999999999999999999999", "source": "parent of the first merge"},
   "required_checks": {"value": ["CI gate"], "assumed": "the list of today"},
   "landings": [
     {"number": 100, "state": {"value": "MERGED", "source": "gh pr view 100"},
      "merge_commit": {"value": "8888888888888888888888888888888888888888", "source": "gh pr view 100"}}],
   "prs": [
     {"number": 101,
      "state": {"value": "OPEN", "source": "PR timeline"},
      "head": {"value": "1111111111111111111111111111111111111111", "source": "merge message"},
      "base": {"value": "main", "assumed": "the base branch of today"},
      "labels": {"value": ["rung:3"], "assumed": "no label is on record"},
      "review_decision": {"value": "", "assumed": "the decision of today"},
      "comments": {"source": "gh pr view 101", "value": [
        {"authorAssociation": "OWNER", "createdAt": "2026-12-01T00:00:00Z", "url": "",
         "body": "## Verdict: APPROVE, pinned to 1111111111111111111111111111111111111111"}]},
      "reviews": {"source": "gh pr view 101", "value": [
        {"id": "R1", "author": {"login": "someone"}, "authorAssociation": "MEMBER", "state": "COMMENTED",
         "submittedAt": "2026-12-01T00:00:00Z", "body": "", "commit": {"oid": "1111111111111111111111111111111111111111"}}]},
      "checks": {"source": "check runs of the head", "value": [
        {"__typename": "CheckRun", "name": "CI gate", "status": "COMPLETED", "conclusion": "SUCCESS",
         "startedAt": "2026-12-01T00:00:00Z", "completedAt": "2026-12-01T00:01:00Z"},
        {"__typename": "StatusContext", "context": "scan", "state": "SUCCESS",
         "startedAt": "2026-12-01T00:00:00Z"}]}}
  ]}

  source        where the value is recorded
  assumed       instead of source: the value, or a part of it, is on no record, and why it was chosen; the output counts and names each such fact
  words         a state, role, status or conclusion that GitHub does not define is an error, never ignored
  merge_commit  given when, and only when, the state is MERGED; `prs` entries take it too
  landings      the merge_after PRs that are not in the batch file; may be left out when there is none
  conclusion    empty, like completedAt, while a check run is not COMPLETED

Exit codes with --batch: 0 the selection is complete, even when it is empty; 2 a file, GitHub or git could not be read in full, or the facts file is incomplete or does not fit the batch file, and no list is printed."###;

const BATCH_BUILD_LONG_ABOUT: &str = r#"Create the local branch of a merge batch from a live `queue-check` selection.

  tm pr queue-check --batch batch.json --json > selection.json
  tm pr batch-build selection.json

Run it inside a checkout of the repository. It creates the branch rollup/<date>, with today's UTC date, on the base commit of the selection: one commit per PR, in the selected order. It prints the branch, each PR with its head, commit, tree and WARN mark, and the checks that `scripts/test_gate.py plan --tier combined` names for the combined change. It runs none of them.

It refuses, and leaves no branch:

  a replay                    only the output of a live selection may be built
  another repository          the selection is for another repository than this checkout
  a base or head that moved   select again; the message names the PR
  a PR that is not open, or that targets another base
  a tree that differs         the merges must give the trees of the selection
  a path no rule classifies   `test_gate.py plan` names it; add a rule, then build again
  an existing rollup/<date>   the branch is never moved or overwritten
  a user.email that is not a users.noreply.github.com address

The plan runs `scripts/test_gate.py` from the combined tree, so scripts of the selected PRs run with your rights and your environment.

The base and the heads are compared with GitHub once, at the start. Holds, reviews and checks are not read again: whoever lands the round must read them, and the heads, again before the merge.

The command pushes nothing, merges nothing on GitHub and writes nothing to it. Your files, index and stash stay as they are.

Exit codes: 0 the branch exists; 2 a refusal or a failed read."#;

/// Flags for `tm pr batch-build` (#14240).
///
/// Test: `cli_parses_pr_batch_build`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrBatchBuildArgs {
    /// The saved `--json` output of a live `tm pr queue-check --batch`.
    #[arg(value_name = "SELECTION")]
    pub(crate) selection: PathBuf,
}

/// Flags for `tm pr queue-check`.
///
/// Why: the merge-queue procedure names a base branch and, optionally, one PR
/// to check rather than the whole queue.
/// What: the base branch, an optional single PR, `--repo`, `--json`, and the
/// `--batch` input file with its optional `--replay` facts (#14240).
/// Test: `cli_parses_pr_queue_check`, `cli_parses_pr_queue_check_batch`,
/// `cli_parses_pr_queue_check_replay`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrQueueCheckArgs {
    /// Check only this PR instead of every open PR on `--base`.
    pub(crate) pr: Option<u64>,

    /// Base branch whose open PRs are checked.
    #[arg(long, default_value = "main")]
    pub(crate) base: String,

    /// `owner/repo` (defaults to the cwd's git remote).
    #[arg(long)]
    pub(crate) repo: Option<String>,

    /// Emit the same verdicts as a JSON array instead of one line per PR; with
    /// `--batch`, the selection as one JSON object.
    #[arg(long)]
    pub(crate) json: bool,

    /// Choose a merge batch from the PRs in this JSON file; `--help` documents
    /// the format.
    #[arg(long, value_name = "FILE", conflicts_with = "pr")]
    pub(crate) batch: Option<PathBuf>,

    /// Take the facts of a past round from this JSON file instead of GitHub;
    /// the output is marked as a replay and must not be built.
    #[arg(
        long,
        value_name = "FACTS",
        requires = "batch",
        conflicts_with = "repo"
    )]
    pub(crate) replay: Option<PathBuf>,
}

/// Flags for `tm pr cleanup` (#7275).
///
/// Why: the command is deliberately almost argument-free — the PR number is
/// the whole input, because the merged PR itself determines every branch,
/// worktree and claim the run touches. `--dry-run` is the only behavioural
/// switch, and there is no `--force`: forcing is what the dirty-worktree
/// refusal exists to prevent.
/// What: the PR number, `--repo`, and `--dry-run`.
/// Test: `cli_parses_pr_cleanup`, `cli_pr_cleanup_help_states_the_steps`.
#[derive(Debug, clap::Args)]
pub(crate) struct PrCleanupArgs {
    /// Merged PR number to clean up after.
    pub(crate) pr: u64,

    /// `owner/repo` (defaults to the cwd's git remote).
    #[arg(long)]
    pub(crate) repo: Option<String>,

    /// Print the plan and issue no mutating command.
    #[arg(long = "dry-run")]
    pub(crate) dry_run: bool,
}
