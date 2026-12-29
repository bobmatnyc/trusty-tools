//! The supervisor sweep over screens: no model call, the `blocked_prompt` flag
//! table, and what reaches the record and the metrics (#14600).
//!
//! Every test drives `run_tick` through [`Sweep`], so the sweep's signature is
//! named in one place.
//! Screens: `REAL`/`BUILT` sources are named in `activity/rules_tests.rs`.
//! Test: this file IS the test module.

use super::*;
use crate::supervisor::poller::TickReport;

/// A Claude Code permission dialog asking `question`.
///
/// REAL: `tests/fixtures/session_screens/permission-1.txt`.
fn dialog(question: &str) -> String {
    include_str!("../../tests/fixtures/session_screens/permission-1.txt")
        .replace(QUESTION, question)
}

const RULE: &str = "────────────────────────────────────────────────────────────";
const QUESTION: &str = "Do you want to proceed?";

/// A screen with the input box open below `body`.
fn boxed(body: &str, footer: &str) -> String {
    format!("{body}\n\n{RULE}\n❯ \n{RULE}\n  {footer}\n")
}

fn working() -> String {
    boxed(
        "⏺ Checking.\n\n✳ Deliberating… (11s · ↓ 1.2k tokens)",
        "⏵⏵ bypass permissions on · esc to interrupt",
    )
}

/// A screen no rule knows; `n` makes each one different.
fn unknown(n: usize) -> String {
    format!("not a known screen {n}\nplain output")
}

/// One supervisor process: what it keeps between sweeps.
///
/// In the commit before the rules this held a counting model stub, which every
/// changed screen called. The sweep has no place for one now.
struct Sweep(UnknownStreaks);

impl Sweep {
    fn new() -> Self {
        Self(UnknownStreaks::default())
    }

    async fn run(&self, mgr: &Arc<SessionManager>) -> TickReport {
        run_tick(mgr, &classify_cfg(), &self.0).await
    }
}

/// One `Active` session over a fake tmux, and the supervisor sweeping it.
struct Rig {
    dir: TempDir,
    _ws: TempDir,
    tmux: Arc<FakeTmux>,
    mgr: Arc<SessionManager>,
    id: ManagedSessionId,
    sweep: Sweep,
}

impl Rig {
    async fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let ws = TempDir::new().unwrap();
        let tmux = FakeTmux::new();
        let mgr = make_manager(&dir, tmux.clone()).await;
        let id = seed_sessions(&mgr, 1, ManagedSessionState::Active, &ws).await[0];
        Self {
            dir,
            _ws: ws,
            tmux,
            mgr,
            id,
            sweep: Sweep::new(),
        }
    }

    /// Sweep once over `screen`.
    async fn see(&self, screen: &str) -> TickReport {
        self.tmux.set_pane(screen);
        self.sweep.run(&self.mgr).await
    }

    /// Sweep `n` times over screens no rule knows.
    async fn see_unknown(&self, n: usize) {
        for i in 0..n {
            self.see(&unknown(i)).await;
        }
    }

    /// The question stored on the record, if the flag is set.
    async fn flag(&self) -> Option<String> {
        let record = self.mgr.get(&self.id).await.expect("record");
        record.blocked_prompt.map(|p| p.question)
    }

    /// A rig whose session is already flagged with [`QUESTION`].
    async fn flagged() -> Self {
        let rig = Self::new().await;
        rig.see(&dialog(QUESTION)).await;
        assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
        rig
    }
}

// ── A1: no model call ────────────────────────────────────────────────────────

/// A changed screen is what used to cost a model call; each one is settled by
/// a rule here, and nothing model-like is passed in.
#[tokio::test]
async fn a_sweep_over_changing_screens_is_settled_by_rules() {
    let rig = Rig::new().await;
    for i in 0..5 {
        let report = rig.see(&format!("line {i}\n{}", working())).await;
        assert_eq!((report.checked, report.settled, report.unclear), (1, 1, 0));
    }
}

/// Each sweep logs one line with its counts and `model calls: 0`.
#[tokio::test]
#[serial_test::serial]
async fn each_sweep_logs_its_counts() {
    use tracing::instrument::WithSubscriber;
    let (buffer, subscriber) = capture_logs();
    let rig = Rig::new().await;
    async {
        rig.see(&dialog(QUESTION)).await;
        rig.see(&working()).await;
        rig.see(&dialog(QUESTION)).await;
        rig.see_unknown(10).await;
        rig.tmux.fail_capture(true);
        rig.sweep.run(&rig.mgr).await;
    }
    .with_subscriber(subscriber)
    .await;
    let lines = buffer.tail(256);
    let sweeps: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.split_once("sweep complete: "))
        .map(|(_, counts)| counts.trim_end())
        .collect();
    let line = |settled, unclear, set, cleared, expired| {
        format!(
            "sessions checked: 1, settled by rule: {settled}, unclear: {unclear}, flags set: \
             {set}, flags cleared: {cleared}, flags expired: {expired}, model calls: 0"
        )
    };
    assert_eq!(sweeps.len(), 14, "{lines:#?}");
    assert_eq!(sweeps[0], line(1, 0, 1, 0, 0));
    assert_eq!(sweeps[1], line(1, 0, 0, 1, 0));
    assert_eq!(sweeps[11], line(0, 1, 0, 0, 0), "ninth unclear screen");
    assert_eq!(sweeps[12], line(0, 1, 0, 0, 1), "tenth");
    assert_eq!(sweeps[13], line(0, 0, 0, 0, 0), "a failed capture");
    let expired = lines.iter().filter(|l| l.contains("prompt expired"));
    assert_eq!(expired.count(), 1, "{lines:#?}");
}

/// `TRUSTY_MPM_SUPERVISOR_CLASSIFY=false` keeps its meaning: no screen is
/// read, so no flag moves.
#[tokio::test]
async fn classify_off_reads_no_screen_and_moves_no_flag() {
    let rig = Rig::flagged().await;
    rig.tmux.set_pane(&working());
    let off = SupervisorConfig {
        classify_idle: false,
        ..classify_cfg()
    };
    let report = run_tick(&rig.mgr, &off, &rig.sweep.0).await;
    assert_eq!((report.checked, report.classified), (0, 0));
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
}

/// A blocked screen with no readable question stores the fixed text.
#[tokio::test]
async fn a_blocked_screen_without_a_question_stores_the_fallback() {
    let rig = Rig::new().await;
    rig.see(&format!("{RULE}\n ❯ 1. Yes\n   2. No\n\n Esc to cancel\n"))
        .await;
    assert_eq!(
        rig.flag().await.as_deref(),
        Some("session is blocked on a permission prompt (classifier)")
    );
}

/// What a sweep file may reach outside itself. A new entry needs a check that
/// it leads to no model.
const ALLOWED: &[&str] = &[
    "anyhow::Result",
    "blocked_flag::UnknownStreaks",
    "blocked_flag::apply",
    "char::is_alphanumeric",
    "char::is_uppercase",
    "char::is_whitespace",
    "chrono::Utc::now",
    "config::SupervisorConfig",
    "crate::activity::ActivityState",
    "crate::activity::ScreenVerdict",
    "crate::activity::classify_screen",
    "crate::core::paths::FrameworkPaths",
    "crate::runtime::launch_spec::reap_orphans",
    "crate::session_manager::ManagedSessionId",
    "crate::session_manager::ManagedSessionState",
    "crate::session_manager::SessionManager",
    "crate::session_manager::SessionRecord",
    "crate::session_manager::box_residual::strip_controls",
    "crate::session_manager::manager::ManagedError",
    "metrics::FleetMetrics",
    "metrics::PendingDecision",
    "metrics::SupervisorRunStats",
    "metrics::attach_context_usage",
    "mgr.capture_pane",
    "mgr.get",
    "mgr.list",
    "mgr.mark_errored",
    "mgr.resume_auto",
    "mgr.sync_blocked_prompt",
    "poller::TickReport",
    "poller::resume_sweep",
    "poller::run_tick",
    "pr_cleanup_tick::due",
    "pr_cleanup_tick::run_sweep",
    "publish::PublishedMetrics",
    "publish::SupervisorMetricsStatus",
    "publish::metrics_path",
    "publish::write_at",
    "std::collections::HashMap",
    "std::collections::HashSet",
    "std::future::Future",
    "std::future::pending",
    "std::ops::Range",
    "std::path::Path",
    "std::path::PathBuf",
    "std::pin::Pin",
    "std::pin::pin",
    "std::sync::Arc",
    "std::sync::Mutex",
    "std::sync::MutexGuard",
    "std::sync::PoisonError",
    "std::time::Instant",
    "std::time::Instant::now",
    "str::chars",
    "str::trim_start",
    "super::blocked_flag",
    "super::blocked_flag::FlagChange",
    "super::blocked_flag::UnknownStreaks",
    "super::cache::ActivityState",
    "super::config::SupervisorConfig",
    "super::dialog::is_view",
    "super::dialog::is_view_under_box",
    "super::dialog::may_choose",
    "super::dialog::open_dialog",
    "super::dialog::transcript_view",
    "super::prompt::Footer",
    "super::prompt::MENU_HINTS",
    "super::prompt::Menu",
    "super::prompt::circled",
    "super::prompt::clean_question",
    "super::prompt::clean_rows",
    "super::prompt::is_counted_agent",
    "super::prompt::is_key",
    "super::prompt::may_ask",
    "super::prompt::numbered_options",
    "super::prompt::open_menu",
    "super::prompt::open_yes_no",
    "super::prompt::plain_options",
    "super::prompt::without_agent_list",
    "super::screen::Frame",
    "super::screen::Program",
    "super::screen::filled",
    "super::screen::is_banner",
    "super::screen::is_divider",
    "super::screen::is_rule",
    "super::screen::lines_of",
    "super::screen::opens_block",
    "super::screen::widest",
    "tokio::select",
    "tokio::signal::ctrl_c",
    "tokio::signal::unix::SignalKind::terminate",
    "tokio::signal::unix::signal",
    "tokio::time::interval",
    "tokio::time::timeout",
    "tracing::debug",
    "tracing::error",
    "tracing::info",
    "tracing::warn",
    "usize::MAX",
    "usize::from",
    // Counts the columns of a text; no I/O.
    "unicode_width::UnicodeWidthStr",
    "trusty_common::credentials::shape_redact::redact",
    "watchdog::DetachedSweep",
    "watchdog::DetachedSweep::new",
    "watchdog::LoopExitGuard::new",
    "watchdog::bounded",
    "watchdog::spawn_heartbeat_watchdog",
];

/// The names one `use` tree brings in, as full paths.
fn use_paths(prefix: &str, tree: &str, out: &mut Vec<String>) {
    let (mut depth, mut start) = (0, 0);
    let mut items = Vec::new();
    for (i, c) in tree.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth -= 1,
            ',' if depth == 0 => {
                items.push(&tree[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(&tree[start..]);
    for item in items.iter().map(|i| i.trim()).filter(|i| !i.is_empty()) {
        match item.split_once('{') {
            Some((head, inner)) => {
                let inner = inner.trim_end();
                let inner = inner.strip_suffix('}').unwrap_or(inner);
                use_paths(&format!("{prefix}{}", head.trim()), inner, out);
            }
            None => {
                let path = item.split(" as ").next().unwrap_or(item).trim();
                out.push(
                    format!("{prefix}{path}")
                        .trim_end_matches("::self")
                        .to_owned(),
                );
            }
        }
    }
}

/// Every path and manager method in `source` that [`ALLOWED`] does not hold.
fn not_allowed(source: &str) -> Vec<String> {
    let code: String = source
        .lines()
        .map(|l| l.split("//").next().unwrap_or(l))
        .filter(|l| !l.trim_start().starts_with("#["))
        .map(|l| format!("{l}\n"))
        .collect();
    let uses = regex::Regex::new(r"\buse\s+([^;]+);").unwrap();
    // A path through a type needs that type's `use`, which is checked.
    let inline = regex::Regex::new(r"(?:^|[^\w:])([a-z_]\w*(?:::\w+)+)").unwrap();
    let methods = regex::Regex::new(r"\bmgr\s*\.\s*(\w+)").unwrap();
    let mut found = Vec::new();
    for tree in uses.captures_iter(&code) {
        use_paths("", &tree[1], &mut found);
    }
    let body = uses.replace_all(&code, "");
    found.extend(inline.captures_iter(&body).map(|c| c[1].to_owned()));
    found.extend(
        methods
            .captures_iter(&body)
            .map(|c| format!("mgr.{}", &c[1])),
    );
    found.retain(|p| !ALLOWED.contains(&p.as_str()));
    found
}

/// Why: with no model in the sweep, no stub can be handed to it, so the claim
/// is held at the source. The sweep's files may use only the listed paths and
/// manager methods, so a classifier, an HTTP client or a helper that leads to
/// one fails here under any name.
/// It cannot catch a model call added inside something already listed, such as
/// `SessionManager::capture_pane`, or behind a new method of a listed type
/// other than the manager.
#[test]
fn the_sweep_reaches_only_listed_code() {
    for (file, text) in [
        ("mod.rs", include_str!("mod.rs")),
        ("poller.rs", include_str!("poller.rs")),
        ("blocked_flag.rs", include_str!("blocked_flag.rs")),
        ("activity/dialog.rs", include_str!("../activity/dialog.rs")),
        ("activity/rules.rs", include_str!("../activity/rules.rs")),
        ("activity/prompt.rs", include_str!("../activity/prompt.rs")),
        ("activity/screen.rs", include_str!("../activity/screen.rs")),
    ] {
        assert_eq!(not_allowed(text), Vec::<String>::new(), "{file}");
    }
}

/// The check above can fail: a renamed classifier, an HTTP client, a helper
/// and a manager method are all reported.
#[test]
fn the_source_check_reports_a_hidden_model_path() {
    for (planted, name) in [
        (
            "use crate::activity::{ActivityState, ActivityMonitor as M};",
            "crate::activity::ActivityMonitor",
        ),
        ("let c = reqwest::Client::new();", "reqwest::Client::new"),
        (
            "let v = super::helpers::ask(&screen).await;",
            "super::helpers::ask",
        ),
        ("let v = mgr\n    .ask(id).await;", "mgr.ask"),
        ("use tokio::net::TcpStream;", "tokio::net::TcpStream"),
    ] {
        assert_eq!(not_allowed(planted), [name], "{planted}");
    }
}

// ── A4: one test per row of the flag table ───────────────────────────────────

#[tokio::test]
async fn row_blocked_sets_the_flag_and_replaces_a_changed_question() {
    let rig = Rig::flagged().await;
    let first = rig.mgr.get(&rig.id).await.unwrap().blocked_prompt;
    rig.see(&dialog(QUESTION)).await;
    let same = rig.mgr.get(&rig.id).await.unwrap().blocked_prompt;
    assert_eq!(same, first, "the same question is not stamped again");
    rig.see(&dialog("Do you want to make this edit?")).await;
    assert_eq!(
        rig.flag().await.as_deref(),
        Some("Do you want to make this edit?")
    );
}

/// One screen per settled state that is not blocked.
fn settled_screens() -> [(&'static str, String); 4] {
    let bypass = "⏵⏵ bypass permissions on";
    [
        ("working", working()),
        ("idle", boxed("❯ /clear\n  ⎿  (no content)", bypass)),
        (
            "done",
            boxed("⏺ Merged.\n\n✻ Cooked for 41s · done 12:00 AM", bypass),
        ),
        ("errored", boxed("⏺ API Error: Request timed out.", bypass)),
    ]
}

#[tokio::test]
async fn row_a_settled_unblocked_screen_clears_the_flag() {
    for (name, screen) in settled_screens() {
        let rig = Rig::flagged().await;
        rig.see(&screen).await;
        assert_eq!(rig.flag().await, None, "{name}");
    }
}

/// REGRESSION (#14600): an `Unknown` verdict cleared the flag as if the prompt
/// had been answered.
#[tokio::test]
async fn row_an_unknown_screen_keeps_the_flag() {
    let rig = Rig::flagged().await;
    rig.see(&unknown(0)).await;
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
}

#[tokio::test]
async fn row_the_tenth_unknown_screen_in_a_row_expires_the_flag() {
    let rig = Rig::flagged().await;
    rig.see_unknown(9).await;
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION), "ninth");
    rig.see(&unknown(9)).await;
    assert_eq!(rig.flag().await, None, "tenth");
}

#[tokio::test]
async fn row_any_other_verdict_resets_the_unknown_count() {
    let rig = Rig::flagged().await;
    rig.see_unknown(9).await;
    rig.see(&dialog(QUESTION)).await;
    rig.see_unknown(9).await;
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
}

/// The count neither rises nor resets on a failed capture: nine unknown
/// screens, a failure, and the next unknown one is still the tenth.
#[tokio::test]
async fn row_a_failed_capture_changes_neither_flag_nor_count() {
    let rig = Rig::flagged().await;
    rig.see_unknown(9).await;
    rig.tmux.fail_capture(true);
    for _ in 0..3 {
        rig.sweep.run(&rig.mgr).await;
    }
    rig.tmux.fail_capture(false);
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
    rig.see(&unknown(9)).await;
    assert_eq!(rig.flag().await, None, "the count was kept at nine");
}

/// A restart: fresh counts, and a manager that reads the records back from the
/// store. The stored flag stands until a rule settles the screen.
#[tokio::test]
async fn row_a_restart_starts_the_count_at_zero_and_keeps_the_flag() {
    for (name, screen) in settled_screens() {
        let mut rig = Rig::flagged().await;
        rig.see_unknown(9).await;
        rig.sweep = Sweep::new();
        rig.mgr = make_manager(&rig.dir, rig.tmux.clone()).await;
        assert_eq!(rig.flag().await.as_deref(), Some(QUESTION), "{name}");
        rig.see_unknown(9).await;
        assert_eq!(rig.flag().await.as_deref(), Some(QUESTION), "{name}");
        // A second restart, so the settling sweep is the first one after it.
        rig.sweep = Sweep::new();
        rig.mgr = make_manager(&rig.dir, rig.tmux.clone()).await;
        let report = rig.see(&screen).await;
        assert_eq!((report.settled, report.flags_cleared), (1, 1), "{name}");
        assert_eq!(rig.flag().await, None, "{name}");
    }
}

// ── Fail-open check: the other error arms ────────────────────────────────────

/// REGRESSION (#14600): a blank capture is a screen nobody read, not a screen
/// without a prompt.
#[tokio::test]
async fn a_blank_capture_changes_neither_flag_nor_count() {
    let rig = Rig::flagged().await;
    for blank in ["", " \n\n  \n", "\u{1b}[0m\n"] {
        for _ in 0..11 {
            rig.see(blank).await;
        }
        assert_eq!(rig.flag().await.as_deref(), Some(QUESTION), "{blank:?}");
    }
}

/// An expiry that could not be saved leaves the flag and is retried on the
/// next unknown sweep, not ten sweeps later.
#[tokio::test]
async fn a_failed_expiry_write_is_retried_on_the_next_sweep() {
    use crate::session_manager::decision_tests::set_mode;

    let rig = Rig::flagged().await;
    rig.see_unknown(9).await;
    set_mode(rig.dir.path(), 0o555);
    rig.see(&unknown(9)).await;
    set_mode(rig.dir.path(), 0o755);
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
    rig.see(&unknown(10)).await;
    assert_eq!(rig.flag().await, None);
}

// ── A5: record and metrics ───────────────────────────────────────────────────

#[tokio::test]
async fn a_prompt_found_by_a_rule_reaches_the_record_and_the_metrics() {
    let rig = Rig::new().await;
    let report = rig.see(&dialog(QUESTION)).await;
    assert_eq!(report.classified, 1);
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
    assert_eq!(surfaced_questions(&rig.mgr).await, vec![QUESTION]);
    rig.see(&working()).await;
    assert!(surfaced_questions(&rig.mgr).await.is_empty());
}

// ── A9: the stored question ──────────────────────────────────────────────────

#[tokio::test]
async fn the_stored_question_is_capped_cleaned_and_redacted() {
    let token = concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789");
    let long = format!("Allow {}?", "word ".repeat(80));
    let ansi = "\u{1b}[1mDo you want\u{1b}[0m to\u{8} \u{1b}]0;title\u{7}proceed?";
    let secret = format!("Run it with {token}?");

    let rig = Rig::new().await;
    rig.see(&dialog(&long)).await;
    let stored = rig.flag().await.expect("over-long");
    assert!(stored.chars().count() <= 200, "{}", stored.chars().count());
    assert!(stored.starts_with("Allow word word"), "{stored}");

    rig.see(&dialog(ansi)).await;
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));

    rig.see(&dialog(&secret)).await;
    let stored = rig.flag().await.expect("secret");
    assert!(!stored.contains(token), "{stored}");
    assert!(stored.starts_with("Run it with [REDACTED"), "{stored}");
}
