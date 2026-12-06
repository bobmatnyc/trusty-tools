//! #12689 regression: no doctor-reachable file runs a child without a bound.
//!
//! Why: `Command::output()`, `.status()` and `.spawn()` wait on a child for
//! as long as it lives, and so do `GhCommand`'s blocking runners. One of them
//! in a file a doctor row spawns from held `tm doctor` past its budget or left
//! the child running after the row answered.
//! What: [`doctor_reachable_files_spawn_only_through_bounded_proc`] reads every
//! production `src/daemon/doctor*.rs` file and the core files the #12689 trace
//! found a doctor row spawning from, skips comments, inline
//! `#[cfg(test)] mod … {}` blocks and a runner's own `fn` line, and fails on
//! any raw runner call not in [`ALLOWED`]. A bounded spawn goes through
//! `crate::core::bounded_proc::run_bounded` or one of its wrappers.
//! Test: `doctor_reachable_files_spawn_only_through_bounded_proc`,
//! `the_spawn_scan_skips_test_modules_and_comments`.

use std::path::{Path, PathBuf};

/// Call shapes that wait on a child with no bound.
const RAW_RUNNERS: &[&str] = &[
    ".output()",
    ".status()",
    ".spawn()",
    ".wait_with_output()",
    ".output_blocking()",
    ".nonempty_stdout_blocking()",
    // #12689: the unbounded tmux runners in `core::tmux`, and the spawn they
    // share; `session_names` reached them through `core::process`.
    "run_tmux(",
    "run_tmux_on(",
    "run_tmux_with_bin(",
    "run_tmux_argv(",
    "run_tmux_argv_with_bin(",
    "disclaimed_output(",
];

/// Files outside `src/daemon/doctor*.rs` that a doctor row spawns from.
const TRACED: &[&str] = &[
    "src/core/doctor_bounded.rs",
    "src/core/harness_root.rs",
    "src/core/git_origin.rs",
    "src/core/push_guard.rs",
    "src/core/gh_account.rs",
    "src/core/architect_bin.rs",
    "src/core/issue_audit_gh.rs",
    "src/session_manager/git_ceiling.rs",
    "src/session_manager/worktree_registry.rs",
    "src/session_manager/worktree_safety.rs",
    "src/session_manager/worktree_reclaim_gh.rs",
    // #12689: the `session_names` default-server probe (`pane_claude`,
    // `find_claude_pid_in_tmux`) and the registry read after it. The rest of
    // `spawn_disclaim` is reached only through `disclaimed_output(`, which
    // [`RAW_RUNNERS`] flags at each call site.
    "src/core/process.rs",
    "src/core/tmux.rs",
    "src/core/spawn_disclaim/timeout.rs",
    "src/session_manager/real_tmux.rs",
];

/// Why `core::tmux`'s own unbounded runners are allowed (#12689).
const TMUX_RUNNER: &str = "the unbounded tmux runner itself; the doctor's tmux reads \
     (`process::tmux_target_pid_on`, `doctor_tmux_options`) are bounded";

/// Why session creation's tmux calls are allowed (#12689).
const TMUX_CREATE: &str = "session creation (`create_managed_session_inner`, \
     `ensure_server_up`, the scrollback options and their probes); no doctor row creates a session";

/// `(file, trimmed line, reason)`: a raw runner no doctor row reaches. The
/// whole trimmed line must match, so the entry allows that line and no other.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "src/core/issue_audit_gh.rs",
        "let out = bind(cmd, gh_env).output_blocking()?.ok()?;",
        "`run` serves the `tm issue audit` CLI; the doctor row calls the bounded \
         `list_open_issues_within`",
    ),
    (
        "src/core/tmux.rs",
        "run_tmux_on(tmux_bin, None, cmd)",
        TMUX_RUNNER,
    ),
    (
        "src/core/tmux.rs",
        "crate::core::spawn_disclaim::disclaimed_output(tmux_bin, &argv)",
        TMUX_RUNNER,
    ),
    (
        "src/core/tmux.rs",
        "run_tmux_with_bin(&resolve_tmux_binary_or_bare(), cmd)",
        TMUX_RUNNER,
    ),
    (
        "src/core/tmux.rs",
        "crate::core::spawn_disclaim::disclaimed_output(tmux_bin, args)",
        TMUX_RUNNER,
    ),
    (
        "src/core/tmux.rs",
        "run_tmux_argv_with_bin(&resolve_tmux_binary_or_bare(), args)",
        TMUX_RUNNER,
    ),
    (
        "src/core/tmux.rs",
        "let chained = run_tmux_argv_with_bin(bin, &chained_argv)?;",
        TMUX_CREATE,
    ),
    (
        "src/core/tmux.rs",
        "run_tmux_on(bin, server, new_session)?",
        TMUX_CREATE,
    ),
    (
        "src/core/tmux.rs",
        "match run_tmux_on(bin, server, &TmuxCommand::StartServer) {",
        TMUX_CREATE,
    ),
    (
        "src/core/tmux.rs",
        "match run_tmux_on(bin, server, cmd) {",
        TMUX_CREATE,
    ),
    // `probe_history_limit` and `probe_alternate_screen`.
    ("src/core/tmux.rs", "match run_tmux_on(", TMUX_CREATE),
    // `send_line`: the literal send, then the Enter.
    (
        "src/core/tmux.rs",
        "let literal_output = run_tmux_on(",
        "`send_line` types into a pane; no doctor row sends keys",
    ),
    (
        "src/core/tmux.rs",
        "run_tmux_on(",
        "`send_line` types into a pane; no doctor row sends keys",
    ),
    (
        "src/session_manager/real_tmux.rs",
        "None => crate::core::tmux::run_tmux(&cmd),",
        "`rename_session`; no doctor row renames a session",
    ),
];

/// Every file the scan reads: the production doctor files, then [`TRACED`].
fn scanned_files(crate_root: &Path) -> Vec<PathBuf> {
    let daemon = crate_root.join("src/daemon");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&daemon)
        .expect("src/daemon")
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
            name.starts_with("doctor") && name.ends_with(".rs") && !name.ends_with("_tests.rs")
        })
        .collect();
    files.sort();
    files.extend(TRACED.iter().map(|rel| crate_root.join(rel)));
    files
}

/// Whether `line` calls a [`RAW_RUNNERS`] shape. A runner's own `fn` line
/// declares it and is not a call (#12689).
fn calls_raw_runner(line: &str) -> bool {
    RAW_RUNNERS
        .iter()
        .any(|r| line.contains(r) && !line.contains(&format!("fn {r}")))
}

/// The `(line number, line)` pairs of `source` outside comments and inline
/// `#[cfg(test)] mod … {` blocks.
fn production_lines(source: &str) -> Vec<(usize, &str)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let next = lines.get(i + 1).map(|l| l.trim()).unwrap_or_default();
        if line.trim() == "#[cfg(test)]" && next.starts_with("mod ") && next.ends_with('{') {
            // Skip to the closing brace at the attribute's own indent.
            let indent = &line[..line.len() - line.trim_start().len()];
            let close = format!("{indent}}}");
            i += 2;
            while i < lines.len() && lines[i] != close {
                i += 1;
            }
        } else if !line.trim_start().starts_with("//") {
            out.push((i + 1, line));
        }
        i += 1;
    }
    out
}

/// #12689 regression: a raw runner in a doctor-reachable file fails here.
/// Red on 2b35f89176: `git_origin.rs` ran `git remote get-url` with
/// `.output()`, and `gh_account.rs` ran `gh` through `output_blocking` on a
/// thread that could not kill it. Red on b7784a682e: `process.rs` ran `ps`
/// with `.output()` and `tmux` through `run_tmux_argv_with_bin`.
#[test]
fn doctor_reachable_files_spawn_only_through_bounded_proc() {
    let crate_root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for file in scanned_files(crate_root) {
        let rel = file
            .strip_prefix(crate_root)
            .unwrap_or(&file)
            .to_string_lossy()
            .into_owned();
        let source = std::fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("{rel} is on the scan list but unreadable: {e}"));
        for (n, line) in production_lines(&source) {
            let raw = calls_raw_runner(line);
            let allowed = ALLOWED
                .iter()
                .any(|(f, text, _)| *f == rel && line.trim() == *text);
            if raw && !allowed {
                found.push(format!("{rel}:{n}: {}", line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "raw subprocess runners in doctor-reachable files; route each through \
         `bounded_proc::run_bounded` (or allowlist it with a reason):\n{}",
        found.join("\n")
    );
}

/// The scan itself: a raw runner is found, and one inside an inline test
/// module, a comment or a runner's own `fn` line is not, so the test above
/// can fail.
#[test]
fn the_spawn_scan_skips_test_modules_and_comments() {
    let source = "fn a() {\n    cmd.output();\n}\n// cmd.status()\n\
                  #[cfg(test)]\nmod tests {\n    cmd.spawn();\n}\nfn b() { x.status() }\n\
                  pub fn run_tmux_on(\n    run_tmux_on(\n";
    let hits: Vec<usize> = production_lines(source)
        .into_iter()
        .filter(|(_, l)| calls_raw_runner(l))
        .map(|(n, _)| n)
        .collect();
    assert_eq!(hits, vec![2, 9, 11]);
}
