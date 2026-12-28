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
/// Source: the dialog in `trusty-architect/tests/wake_send_path.rs`.
fn dialog(question: &str) -> String {
    format!(
        "⏺ Bash(rm -rf build/)\n\n{RULE}\n Bash command\n\n   rm -rf build/\n   \
         Remove the build dir\n\n {question}\n ❯ 1. Yes\n   2. Yes, and don't ask again\n   \
         3. No, and tell Claude what to do differently (esc)\n\n Esc to cancel · Tab to amend\n"
    )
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

/// Why: with no model in the sweep, no stub can be handed to it, so the claim
/// is held at the source: no sweep file may name a model type outside comments.
#[test]
fn the_sweep_sources_name_no_model_path() {
    let sources = [
        ("mod.rs", include_str!("mod.rs")),
        ("poller.rs", include_str!("poller.rs")),
        ("config.rs", include_str!("config.rs")),
        ("blocked_flag.rs", include_str!("blocked_flag.rs")),
        ("activity/rules.rs", include_str!("../activity/rules.rs")),
        ("activity/prompt.rs", include_str!("../activity/prompt.rs")),
        ("activity/screen.rs", include_str!("../activity/screen.rs")),
        (
            "commands/supervisor.rs",
            include_str!("../bin/tm/commands/supervisor.rs"),
        ),
    ];
    for (file, text) in sources {
        for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
            for name in [
                "ActivityMonitor",
                "Classifier",
                "inference",
                "LLM_MODEL",
                "InferenceAdapter",
            ] {
                assert!(!line.contains(name), "{file} names {name}: {line}");
            }
        }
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

#[tokio::test]
async fn row_a_settled_unblocked_screen_clears_the_flag() {
    let bypass = "⏵⏵ bypass permissions on";
    for (name, screen) in [
        ("working", working()),
        ("idle", boxed("❯ /clear\n  ⎿  (no content)", bypass)),
        (
            "done",
            boxed("⏺ Merged.\n\n✻ Cooked for 41s · done 12:00 AM", bypass),
        ),
        ("errored", boxed("⏺ API Error: Request timed out.", bypass)),
    ] {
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

#[tokio::test]
async fn row_a_restart_starts_the_count_at_zero_and_keeps_the_flag() {
    let mut rig = Rig::flagged().await;
    rig.see_unknown(9).await;
    rig.sweep = Sweep::new();
    rig.see_unknown(9).await;
    assert_eq!(rig.flag().await.as_deref(), Some(QUESTION));
    rig.see(&working()).await;
    assert_eq!(rig.flag().await, None, "a rule still applies after it");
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
