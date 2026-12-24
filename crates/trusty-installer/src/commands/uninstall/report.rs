//! What `tctl uninstall` did, what it kept, and what is left (#13842).
//!
//! Why: an uninstall that keeps data, skips other projects' files and cannot
//! see a running `serve --stdio` must say so, or the operator reads "removed"
//! as "gone". `--json` must still be one object, failures included.
//! What: [`Report`] holds the steps and the exit code; [`notes`] reads the kept
//! data dir and log size, the live processes, the held webhook deliveries, the
//! leftover MCP entries in cwd and its parents, and an old-tm warning, all
//! read-only. [`Report::emit`] prints it and returns the exit code.
//! Test: `uninstall_tests.rs` (`notes_*`, `process_scan_*`, JSON shape).

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::preflight::PathHit;
use super::steps::{self, check, read_mcp};
use super::{Host, EXIT_FAILED, EXIT_OK, EXIT_USAGE};

/// The oldest tm that does not re-add the user-wide entry before each session.
const TM_FLOOR: &str = "2.0.0-rc.2";

/// The run's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    /// Something was removed (exit 0).
    Removed,
    /// Nothing was left to remove (exit 0).
    AlreadyAbsent,
    /// A dry run (exit 0).
    Planned,
    /// A step failed (exit 2).
    Failed,
    /// Usage error, no confirmation or a declined prompt (exit 3).
    UsageError,
}

/// One step's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StepStatus {
    /// Ran and succeeded.
    Done,
    /// Nothing to do.
    Noop,
    /// Not run, for the stated reason.
    Skipped,
    /// Failed; the run stopped here.
    Failed,
    /// A dry run's plan.
    Planned,
}

/// One row of the report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Step {
    /// One of the `steps::*` names.
    pub(crate) name: &'static str,
    /// Outcome.
    pub(crate) status: StepStatus,
    /// What happened, or why not.
    pub(crate) detail: String,
}

impl Step {
    fn new(name: &'static str, status: StepStatus, detail: String) -> Self {
        Self {
            name,
            status,
            detail,
        }
    }
    pub(crate) fn done(name: &'static str, detail: String) -> Self {
        Self::new(name, StepStatus::Done, detail)
    }
    pub(crate) fn noop(name: &'static str, detail: String) -> Self {
        Self::new(name, StepStatus::Noop, detail)
    }
    pub(crate) fn skipped(name: &'static str, detail: String) -> Self {
        Self::new(name, StepStatus::Skipped, detail)
    }
    pub(crate) fn failed(name: &'static str, detail: String) -> Self {
        Self::new(name, StepStatus::Failed, detail)
    }
    pub(crate) fn planned(name: &'static str, detail: String) -> Self {
        Self::new(name, StepStatus::Planned, detail)
    }
}

/// A kept directory and its size on disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct KeptDir {
    /// The path.
    pub(crate) path: PathBuf,
    /// Whether it exists.
    pub(crate) exists: bool,
    /// Bytes in its regular files, symlinks not followed.
    pub(crate) bytes: u64,
}

/// Live member processes, from `ps`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Processes {
    /// Running `<member> serve --stdio` processes; `None` when `ps` failed.
    pub(crate) serve_stdio: Option<usize>,
    /// Member processes whose parent is trusty-console.
    pub(crate) console_children: Option<usize>,
    /// Why `ps` could not answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

/// A `.mcp.json` in cwd or a parent that still names the member.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct LeftoverMcp {
    /// The file.
    pub(crate) path: PathBuf,
    /// Its git state.
    pub(crate) git: String,
    /// A command that removes the entry; tctl runs none.
    pub(crate) remove: String,
}

/// The read-only part of the report.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Notes {
    /// Leftover entries in cwd and its parents only.
    pub(crate) leftover_mcp: Vec<LeftoverMcp>,
    /// The member's data directory, kept.
    pub(crate) data_dir: Option<KeptDir>,
    /// `~/.trusty-review`, kept.
    pub(crate) logs: KeptDir,
    /// Live processes.
    pub(crate) processes: Processes,
    /// Webhook deliveries held in the kept inbox; `None` when unreadable or n/a.
    pub(crate) webhook_held: Option<usize>,
    /// The tm-too-old warning, when tm reports a version below the floor.
    pub(crate) old_tm: Option<String>,
    /// The fixed lines: other MCP files, kept items, webhook, reinstall, tools.
    pub(crate) lines: Vec<String>,
}

/// The whole report; `--json` prints exactly this, once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Report {
    /// Always `uninstall`.
    pub(crate) command: &'static str,
    /// The member asked for.
    pub(crate) member: Option<String>,
    /// Whether this was `--dry-run`.
    pub(crate) dry_run: bool,
    /// The outcome.
    pub(crate) status: Status,
    /// The process exit code.
    pub(crate) exit_code: i32,
    /// The failing step's detail, or the usage error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    /// Every PATH hit preflight classified.
    pub(crate) path_hits: Vec<PathHit>,
    /// The steps, in order.
    pub(crate) steps: Vec<Step>,
    /// Kept data, processes, leftovers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) notes: Option<Notes>,
}

impl Report {
    /// An empty report for `member`; [`Report::finish`] sets the outcome.
    pub(crate) fn new(member: &str, dry_run: bool) -> Self {
        Self {
            command: "uninstall",
            member: Some(member.to_owned()),
            dry_run,
            status: Status::AlreadyAbsent,
            exit_code: EXIT_OK,
            error: None,
            path_hits: Vec::new(),
            steps: Vec::new(),
            notes: None,
        }
    }

    /// A usage error (exit 3); nothing ran.
    pub(crate) fn usage(member: Option<String>, dry_run: bool, why: String) -> Self {
        Self {
            member,
            status: Status::UsageError,
            exit_code: EXIT_USAGE,
            error: Some(why),
            ..Self::new("", dry_run)
        }
    }

    /// A failure before preflight could run (exit 2).
    pub(crate) fn failed_early(member: String, dry_run: bool, why: String) -> Self {
        Self {
            status: Status::Failed,
            exit_code: EXIT_FAILED,
            error: Some(why),
            ..Self::new(&member, dry_run)
        }
    }

    /// Appends a step.
    pub(crate) fn push(&mut self, step: Step) {
        self.steps.push(step);
    }

    /// Derives the status and exit code from the steps.
    ///
    /// What: a failed step is exit 2; a dry run is `planned`; otherwise
    /// `removed` when a binary, shim, record entry or project MCP key went,
    /// else `already_absent`, both exit 0.
    pub(crate) fn finish(mut self) -> Self {
        let changing = [
            steps::REMOVE,
            steps::MISE,
            steps::FORGET,
            steps::MCP_PROJECT,
        ];
        if let Some(failed) = self.steps.iter().find(|s| s.status == StepStatus::Failed) {
            self.status = Status::Failed;
            self.exit_code = EXIT_FAILED;
            self.error = Some(format!("{}: {}", failed.name, failed.detail));
        } else if self.dry_run {
            self.status = Status::Planned;
        } else if self
            .steps
            .iter()
            .any(|s| s.status == StepStatus::Done && changing.contains(&s.name))
        {
            self.status = Status::Removed;
        }
        self
    }

    /// Prints the report (one JSON object with `json`) and returns the exit code.
    pub(crate) fn emit(&self, json: bool) -> i32 {
        if json {
            if crate::output::render_json(self).is_err() {
                eprintln!("tctl uninstall: failed to write JSON output");
                return EXIT_FAILED;
            }
        } else {
            self.print_human();
        }
        self.exit_code
    }

    fn print_human(&self) {
        let member = self.member.as_deref().unwrap_or("<member>");
        if self.status == Status::UsageError {
            eprintln!("tctl uninstall: {}", self.error.as_deref().unwrap_or(""));
            return;
        }
        let mode = if self.dry_run { " (dry run)" } else { "" };
        println!(
            "tctl uninstall {member}{mode}: {}",
            status_word(self.status)
        );
        for step in &self.steps {
            println!(
                "  {:<8} {:<16} {}",
                step_word(step.status),
                step.name,
                step.detail
            );
        }
        if let Some(notes) = &self.notes {
            print_notes(notes);
        }
        if let Some(error) = &self.error {
            eprintln!("tctl uninstall: {error}");
        }
    }
}

fn status_word(status: Status) -> &'static str {
    match status {
        Status::Removed => "removed",
        Status::AlreadyAbsent => "already absent",
        Status::Planned => "planned, nothing changed",
        Status::Failed => "FAILED",
        Status::UsageError => "usage error",
    }
}

fn step_word(status: StepStatus) -> &'static str {
    match status {
        StepStatus::Done => "done",
        StepStatus::Noop => "noop",
        StepStatus::Skipped => "skipped",
        StepStatus::Failed => "FAILED",
        StepStatus::Planned => "plan",
    }
}

fn print_notes(notes: &Notes) {
    println!("Kept:");
    if let Some(data) = &notes.data_dir {
        println!("  data dir  {}", describe(data));
    }
    println!("  logs      {}", describe(&notes.logs));
    let count = |n: Option<usize>| n.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
    println!(
        "Running: {} `serve --stdio` process(es), {} trusty-console child(ren){}",
        count(notes.processes.serve_stdio),
        count(notes.processes.console_children),
        notes
            .processes
            .error
            .as_deref()
            .map(|e| format!(" ({e})"))
            .unwrap_or_default()
    );
    if !notes.leftover_mcp.is_empty() {
        println!("Leftover MCP entries (not edited):");
        for left in &notes.leftover_mcp {
            println!("  {} ({}): {}", left.path.display(), left.git, left.remove);
        }
    }
    if let Some(warning) = &notes.old_tm {
        println!("{warning}");
    }
    for line in &notes.lines {
        println!("{line}");
    }
}

fn describe(dir: &KeptDir) -> String {
    if dir.exists {
        format!("{} ({} bytes)", dir.path.display(), dir.bytes)
    } else {
        format!("{} (absent)", dir.path.display())
    }
}

/// Reads the report's notes; read-only, so a dry run may call it too.
///
/// Test: `notes_report_kept_data_inbox_and_leftovers_13842`.
pub(crate) fn notes(host: &Host<'_>, member: &str) -> Notes {
    let kept = |path: PathBuf| KeptDir {
        exists: path.exists(),
        bytes: dir_bytes(&path),
        path,
    };
    let webhook = host
        .inbox_root
        .as_ref()
        .map(|root| trusty_common::webhook_relay::held_count(root).map_err(|e| e.to_string()));
    let mut lines = vec![
        format!(
            "Other projects' `.mcp.json` files are not scanned; `~/.claude.json` and tm's \
             `claude-config/.claude.json` may also still hold a {member} entry."
        ),
        "Also kept: the shared credential store, trusty-search and trusty-analyze.".to_owned(),
    ];
    if let Some(held) = &webhook {
        lines.push(format!(
            "Webhook inbox: {} held deliveries kept; trusty-console's `review` webhook target \
             no longer starts, and the GitHub webhook registration is the operator's to remove.",
            held.as_ref()
                .map_or_else(|e| format!("unknown ({e})"), |n| n.to_string())
        ));
    }
    lines.extend([
        format!("Reinstall: `tctl install {member}` restores only this directory's entry;"),
        format!("  `tm mcp add {member} -- {member} serve --stdio` restores tm-wide use."),
        format!(
            "Lost tools: `code-critic` and `version-control` lose their `mcp__{member}` tools."
        ),
    ]);
    Notes {
        leftover_mcp: leftover_mcp(host, member),
        data_dir: host.data_dir.clone().map(kept),
        logs: kept(host.home.join(format!(".{member}"))),
        processes: processes(host, member),
        webhook_held: webhook.and_then(Result::ok),
        old_tm: old_tm(host, member),
        lines,
    }
}

/// Bytes in the regular files under `path`, symlinks not followed.
pub(crate) fn dir_bytes(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if !meta.is_dir() {
        return if meta.is_file() { meta.len() } else { 0 };
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|e| dir_bytes(&e.path())).sum())
        .unwrap_or(0)
}

/// Every `.mcp.json` in cwd and its parents that names `member`.
fn leftover_mcp(host: &Host<'_>, member: &str) -> Vec<LeftoverMcp> {
    host.cwd
        .ancestors()
        .filter_map(|dir| {
            let path = dir.join(crate::commands::ensure::mcp_patch::MCP_FILE);
            let doc = read_mcp(&path).ok()??;
            doc.get("mcpServers")?.get(member)?;
            Some(LeftoverMcp {
                git: git_state(host, dir),
                remove: format!(
                    "cd {} && claude mcp remove --scope project {member}",
                    dir.display()
                ),
                path,
            })
        })
        .collect()
}

fn git_state(host: &Host<'_>, dir: &Path) -> String {
    let Some(git) = host.which("git") else {
        return "git not on PATH".to_owned();
    };
    let dir = dir.to_string_lossy();
    let tracked = ["-C", &dir, "ls-files", "--error-unmatch", "--", ".mcp.json"];
    if check(host.runner.run(&git, &tracked)).is_ok() {
        return "tracked by git".to_owned();
    }
    match check(
        host.runner
            .run(&git, &["-C", &dir, "rev-parse", "--is-inside-work-tree"]),
    ) {
        Ok(out) if out.stdout.trim() == "true" => "untracked, in a git work tree".to_owned(),
        _ => "not in a git work tree".to_owned(),
    }
}

fn processes(host: &Host<'_>, member: &str) -> Processes {
    let unknown = |error: String| Processes {
        serve_stdio: None,
        console_children: None,
        error: Some(error),
    };
    let Some(ps) = host.which("ps") else {
        return unknown("ps not on PATH".to_owned());
    };
    match check(host.runner.run(&ps, &["-axo", "pid=,ppid=,command="])) {
        Ok(out) => {
            let (serve, console) = scan_processes(&out.stdout, member);
            Processes {
                serve_stdio: Some(serve),
                console_children: Some(console),
                error: None,
            }
        }
        Err(why) => unknown(format!("ps failed: {why}")),
    }
}

/// Counts `<member> serve --stdio` processes and member processes whose parent
/// is trusty-console, from `ps -axo pid=,ppid=,command=` output.
///
/// Test: `process_scan_counts_serve_stdio_and_console_children_13842`.
pub(crate) fn scan_processes(ps: &str, member: &str) -> (usize, usize) {
    let rows: Vec<(&str, &str, Vec<&str>)> = ps
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            Some((words.next()?, words.next()?, words.collect()))
        })
        .collect();
    let program = |argv: &[&str]| {
        argv.first()
            .and_then(|a| Path::new(a).file_name())
            .and_then(|n| n.to_str())
            .map(str::to_owned)
    };
    let is_member = |argv: &[&str]| program(argv).as_deref() == Some(member);
    let serve = rows
        .iter()
        .filter(|(_, _, argv)| {
            is_member(argv) && argv.windows(2).any(|w| w == ["serve", "--stdio"])
        })
        .count();
    let console = rows
        .iter()
        .filter(|(_, ppid, argv)| {
            is_member(argv)
                && rows.iter().any(|(pid, _, parent)| {
                    pid == ppid && program(parent).as_deref() == Some("trusty-console")
                })
        })
        .count();
    (serve, console)
}

/// The old-tm warning; untested by ruling (#13842 comment, item 5).
fn old_tm(host: &Host<'_>, member: &str) -> Option<String> {
    let tm = host.which("tm")?;
    let out = check(host.runner.run(&tm, &["--version"])).ok()?;
    let floor = semver::Version::parse(TM_FLOOR).ok()?;
    let version = out
        .stdout
        .split_whitespace()
        .find_map(|w| semver::Version::parse(w.trim_start_matches('v')).ok())?;
    (version < floor).then(|| {
        format!(
            "Warning: tm {version} is older than {TM_FLOOR} and re-adds the user-wide {member} \
             entry before every session; upgrade it with `tctl upgrade trusty-mpm`."
        )
    })
}
