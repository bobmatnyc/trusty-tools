//! `tm issue` state-management command group (#1246).
//!
//! Why: extracted from `cli.rs` (issue #2603) to keep the top-level file
//! under the 500-SLOC production cap.
//! What: [`IssueCmd`] — `seed-labels`/`transition`/`current`/`states`/
//! `standard`/`seed-config`/`repair`/`audit`/`epic`, and [`BoardCmd`]
//! (`tm issue board`, #10276).
//! Test: `cli_parses_issue_*` in `tests.rs`.

use clap::Subcommand;

/// Verbs for the `tm issue` state-management command group (#1246).
///
/// Why: each operation (seed labels, transition state, inspect, repair) is a
/// distinct, scriptable verb; a sub-subcommand enum keeps them discoverable and
/// individually parseable.
/// What: `SeedLabels` (idempotent create-missing), `Transition` (validated
/// atomic state change), `Current` (read state from labels), `States` (list the
/// model), `Standard` (print the effective ticketing standard, #6918),
/// `SeedConfig` (write the default lifecycle YAML plus the `agents.ticketing`
/// block, #7067), `Repair` (resolve a multi-state issue), `Audit` (verify a
/// filed issue against the standard, #7097), `Owner` (who owns it, #8250).
/// Test: `cli_parses_issue_*` in `tests.rs`.
#[derive(Debug, Subcommand)]
pub(crate) enum IssueCmd {
    /// Create any missing labels (states + extra families) in the repo.
    SeedLabels {
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// Print what would be created without creating anything.
        #[arg(long)]
        dry_run: bool,
        /// Seed only these labels (#7983). Repeatable. A value ending in `:` or
        /// `/` selects that family (`status:`, `ws/`); any other value is an
        /// exact label name. A value matching nothing is an error.
        #[arg(long, value_name = "NAME_OR_FAMILY")]
        only: Vec<String>,
    },
    /// Move an issue to `<to-state>`, validating the edge against the model.
    ///
    /// An in-progress target first checks who owns the issue (#8250). A free
    /// issue is claimed with a comment that carries the first line of `--note`;
    /// an issue that is owned or unclear is refused and nothing changes.
    Transition {
        /// Issue number (e.g. `1232`).
        issue: u64,
        /// Target state name (e.g. `approved`).
        to_state: String,
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// Optional note appended to the transition audit comment.
        #[arg(long)]
        note: Option<String>,
    },
    /// Report an issue's current state, derived from its labels.
    Current {
        /// Issue number.
        issue: u64,
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
    /// List the configured states and transitions (reads YAML only).
    States {
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
    /// Print the ticketing standard in effect (#6918; reads config, no `gh`).
    Standard {
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
    /// Write the default lifecycle model and the `agents.ticketing` block to the user config path.
    SeedConfig {
        /// Overwrite an existing user config file.
        #[arg(long)]
        force: bool,
    },
    /// Verify a filed issue carries a project, a milestone, and a component label (#7097).
    Audit {
        /// Issue number. Omit and pass `--recent`/`--since` to audit a window.
        #[arg(conflicts_with_all = ["recent", "since"])]
        issue: Option<u64>,
        /// Audit the N most recently created OPEN issues instead.
        #[arg(long, conflicts_with = "since")]
        recent: Option<usize>,
        /// Audit every OPEN issue created on or after this `YYYY-MM-DD` date.
        #[arg(long)]
        since: Option<String>,
    },
    /// File and maintain an epic tracker and its phase issues (#8447).
    #[command(subcommand)]
    Epic(EpicCmd),
    /// Create, reconcile, check and attach to the repo's standard GitHub Projects board (#10276).
    #[command(subcommand)]
    Board(BoardCmd),
    /// List the ready issues to take next, ranked by goal, priority and age.
    ///
    /// Ready means a ready board Status or a ready status label; an issue
    /// without acceptance criteria or assigned to someone else is skipped.
    Next {
        /// `owner/repo`; defaults to the current directory's repo.
        #[arg(long)]
        repo: Option<String>,
        /// Goal id (`G01`) from the Architect's goals.md, ranked first.
        #[arg(long)]
        goal: Option<String>,
        /// Most issues to list.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Print JSON.
        #[arg(long)]
        json: bool,
        /// Ignore the 10-minute cache: fetch now and rewrite it.
        #[arg(long)]
        refresh: bool,
    },
    /// Say who owns an issue: free, mine, owned or unclear (read-only, #8250).
    ///
    /// Exit code: 0 free, 10 mine, 11 owned, 12 unclear. The rule is the "Issue
    /// ownership" section of the `tm-ticketing` skill. A shared GitHub login
    /// does not prove who wrote a comment.
    Owner {
        /// Issue number.
        issue: u64,
        /// Print JSON.
        #[arg(long)]
        json: bool,
    },
    /// Print the prompt-injection scan's positives, grouped by issue and rule.
    ///
    /// Reads the local log only. Ends with the read paths the scan does not cover.
    InjectionReport {
        /// Window to report: `<n>d`, `<n>h` or `<n>m`.
        #[arg(long, default_value = "7d")]
        since: String,
    },
    /// Resolve a mid-transition issue carrying multiple state labels.
    Repair {
        /// Issue number.
        issue: u64,
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
}

/// Verbs for the `tm issue epic` command group (#8447).
///
/// Why: filing an epic by hand is eleven ordered `gh` calls whose partway
/// failure is normal, and regenerating its `phases` block by hand is a session
/// retyping a markdown table — the drift `TICKETING.md`'s `epics.*` rules exist
/// to prevent. Two verbs make the deterministic half code.
/// What: `Create` (parse a committed plan document, file the tracker, rename it
/// once its number is known, then file each phase as a native sub-issue),
/// `Sync` (regenerate the `phases` block wholesale from live child state),
/// `Defer` (append one row to the `deferred` block, #8448) and `Close` (refuse
/// while a phase is open, post the outcome→evidence comment, close, #8448).
/// Test: `cli_parses_issue_epic_create`,
/// `cli_parses_issue_epic_create_repeatable_components`,
/// `cli_parses_issue_epic_sync`, `cli_parses_issue_epic_defer`,
/// `cli_parses_issue_epic_close`.
#[derive(Debug, Subcommand)]
pub(crate) enum EpicCmd {
    /// File an epic tracker and its phase issues from a committed plan document.
    Create {
        /// Path to the plan document; it must already be on `origin/main`.
        #[arg(long, value_name = "PATH")]
        from: std::path::PathBuf,
        /// Milestone title applied to the tracker and to every phase.
        #[arg(long, value_name = "TITLE")]
        milestone: Option<String>,
        /// Component label. Repeatable; at least one is required.
        #[arg(long, value_name = "LABEL")]
        component: Vec<String>,
        /// Type label each phase issue carries (one of the existing six).
        #[arg(long, value_name = "TYPE", default_value = "enhancement")]
        phase_type: String,
        /// Owner-scoped GitHub Projects number to attach each issue to.
        #[arg(long, value_name = "NUMBER")]
        project: Option<u64>,
        /// Workstream name behind `ws/<session>`; defaults to the tmux session.
        #[arg(long, value_name = "NAME")]
        session: Option<String>,
        /// Resume into an existing tracker instead of searching for one.
        #[arg(long, value_name = "NUMBER")]
        tracker: Option<u64>,
        /// Report what would be filed without mutating anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Regenerate a tracker's `phases` block from its live child issues.
    Sync {
        /// The tracker's issue number.
        epic: u64,
    },
    /// Append one row to a tracker's `deferred` block (#8448).
    Defer {
        /// The tracker's issue number.
        epic: u64,
        /// The scope removed from the plan, or the gap it leaves.
        #[arg(long, value_name = "TEXT")]
        item: String,
        /// Why it left the plan.
        #[arg(long, value_name = "TEXT")]
        why: String,
        /// Where it went — an issue reference, or `unscheduled`.
        #[arg(long = "where", value_name = "TEXT")]
        destination: String,
    },
    /// Close a tracker once every phase is closed, posting the outcome→evidence comment (#8448).
    Close {
        /// The tracker's issue number.
        epic: u64,
        /// `O<n>: <what proves it>` — exactly one per outcome the tracker body declares. Repeatable.
        #[arg(long, value_name = "O<n>: TEXT")]
        evidence: Vec<String>,
    },
}

/// Verbs for the `tm issue board` command group (#10276).
///
/// Why: each repo adopting the workflow gets the standard board
/// (`board-v1.yaml`) created from nothing, kept in step, and checked; issues
/// the workflow files are put on it by code (epic #10274).
/// What: `Init` (create the board; dry run unless `--apply`), `Apply`
/// (idempotent reconcile, optional backfill; dry run unless `--apply`),
/// `Check` (read-only drift report), `Show` (print the embedded spec) and
/// `Add` (put one issue on the repo's board).
/// Test: `cli_parses_issue_board_verbs_10276` in `board/verb_tests.rs`.
#[derive(Debug, Subcommand)]
pub(crate) enum BoardCmd {
    /// Create a standard board for a repo from nothing (dry run unless --apply).
    Init {
        /// Owner of the new board: an organisation or user login.
        #[arg(long, value_name = "LOGIN")]
        owner: String,
        /// The repository to link, as `owner/repo`.
        #[arg(long, value_name = "OWNER/REPO")]
        repo: String,
        /// Board title; defaults to the repository name.
        #[arg(long, value_name = "TITLE")]
        title: Option<String>,
        /// A Status option this repo's board omits. Repeatable.
        #[arg(long, value_name = "OPTION")]
        drop_option: Vec<String>,
        /// Create the board. Without it, print the plan and make no change.
        #[arg(long)]
        apply: bool,
    },
    /// Reconcile the repo's board to the spec (dry run unless --apply).
    Apply {
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// The repository, as `owner/repo`; defaults to the current checkout's.
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
        /// Make the changes. Without it, print the plan and make no change.
        #[arg(long)]
        apply: bool,
        /// Also add the repo's open issues to the board (paged, paced, resumable).
        #[arg(long)]
        backfill: bool,
        /// With --backfill: set each issue's Status from its status:* label.
        #[arg(long, requires = "backfill")]
        status_from_labels: bool,
        /// Pause between backfill writes, in milliseconds.
        #[arg(long, value_name = "MS", default_value_t = 1000)]
        pace_ms: u64,
    },
    /// Report drift between the repo's board and the spec (read-only).
    Check {
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// The repository, as `owner/repo`; defaults to the current checkout's.
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
    },
    /// Print the embedded board spec and its version.
    Show,
    /// Add issue N to the board the repo's `project:` block names.
    Add {
        /// Issue number.
        issue: u64,
        /// Explicit path to an issue-state YAML (overrides discovery).
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// The repository, as `owner/repo`; defaults to the current checkout's.
        #[arg(long, value_name = "OWNER/REPO")]
        repo: Option<String>,
    },
}
