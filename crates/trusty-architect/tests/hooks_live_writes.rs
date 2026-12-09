//! The router's live writes and their fail-open arms (#12599 PR 5 Stage 2).
//!
//! Why: once the Architect's PostToolUse, UserPromptSubmit and Stop entries
//! run the router, its writes land in the live checkout, so each way a write
//! can fail must end as the Python entry ends (criterion 6), and a run that
//! must not touch live files must still get the shadow.
//! What: each arm rebuilds a fault case of `golden_route.json` (a write
//! target made a file, a directory or removed, then run through the frozen
//! Python at 46b4c60a96) and routes it through the entry's rule alone: the
//! stdout, every file written and the children started are the Python's;
//! where the Python's stderr (dropped by its `.sh` wrapper) has a line, the
//! router names the failure on its own stderr. The apply arm uses a fake
//! apply that fails. The mode test pins where each entry point writes.
//! Test: this file.

mod hooks_support;

use std::sync::Arc;

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::hooks::cli;
use trusty_architect::hooks::rules::{RuleSet, load};

use hooks_support::{FakeEffects, Run, case, entries, fill, golden, routed_with, text, world};

/// The embedded set cut to `id`.
fn only(w: &std::path::Path, id: &str) -> RuleSet {
    let mut set = load(Some(w)).0;
    set.rules.retain(|r| r.id == id);
    assert_eq!(set.rules.len(), 1, "no embedded rule {id}");
    set
}

/// The golden entry `id` of `c`.
fn entry<'c>(c: &'c Value, id: &str) -> &'c Value {
    entries(c)
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("no entry {id}"))
}

/// Routes the fault case `name` through `id` alone and asserts the Python's
/// stdout, files written and children; `stderr` must appear on the router's
/// stderr when given. Returns the run.
fn arm(name: &str, id: &str, fx: &FakeEffects, stderr: Option<&str>) -> Run {
    let g = golden();
    let c = case(&g, name);
    let (_d, w) = world(&g, c);
    let run = routed_with(&g, c, &w, &only(&w, id), fx, &[]);
    let e = entry(c, id);
    assert_eq!(
        run.out.stdout,
        fill(text(e, "stdout"), &w),
        "{name}: stdout"
    );
    let want: std::collections::BTreeMap<String, Option<String>> = e["writes"]
        .as_object()
        .expect("writes")
        .iter()
        .map(|(k, v)| (k.clone(), v.as_str().map(|s| fill(s, &w))))
        .collect();
    assert_eq!(
        run.writes, want,
        "{name}: files written\nstderr: {}",
        run.out.stderr
    );
    let spawned = e["spawned"].as_array().expect("spawned").len();
    assert_eq!(run.seen.spawned.len(), spawned, "{name}: spawned");
    if let Some(line) = stderr {
        assert!(
            run.out.stderr.contains(line),
            "{name}: stderr {:?}",
            run.out.stderr
        );
    }
    run
}

/// Why: the ilio directory may be unusable (`$ILIO_DIR` a file).
/// What: the metrics record raises, the script's `main` swallows it: no
/// block, nothing written. Test: this test.
#[test]
fn an_ilio_dir_that_is_a_file_prints_nothing() {
    arm(
        "stop-fault-ilio-file",
        "ilio-stop",
        &FakeEffects::default(),
        None,
    );
}

/// Why: the reject counter may be unwritable.
/// What: the metrics row is written, the counter write raises, no block.
/// Test: this test.
#[test]
fn an_unwritable_reject_counter_prints_nothing() {
    arm(
        "stop-fault-rejects-dir",
        "ilio-stop",
        &FakeEffects::default(),
        None,
    );
}

/// Why: the dedupe state's directory may be missing.
/// What: `_save` swallows the OSError (no state file, no line); the
/// escalation save fails and says so in the context, as the script does.
/// Test: this test.
#[test]
fn a_missing_inbox_saves_no_state_and_still_prints_the_context() {
    let run = arm(
        "post-fault-no-inbox",
        "pending-answers-post-tool",
        &FakeEffects::default(),
        None,
    );
    assert!(
        !run.out.stderr.contains("cannot create"),
        "{}",
        run.out.stderr
    );
}

/// Why: the owner-queue lock may be unusable.
/// What: the owner signal is not recorded (settings unchanged), the rest of
/// the context and writes go on; the router names it on stderr.
/// Test: this test.
#[test]
fn a_locked_out_store_records_no_owner_signal() {
    arm(
        "post-fault-store-lock-dir",
        "pending-answers-post-tool",
        &FakeEffects::default(),
        Some("owner signal not recorded"),
    );
}

/// Why: the escalation state save may fail.
/// What: the context carries `PM MESSAGES: unread check failed (...)` with
/// the script's error on `pm-escalation.json.tmp`. Test: this test.
#[test]
fn a_failed_escalation_save_is_named_in_the_context() {
    arm(
        "post-fault-escalation-tmp-dir",
        "pending-answers-post-tool",
        &FakeEffects::default(),
        Some("hooks: live: pm messages: "),
    );
}

/// Why: the model-case tick may not be startable.
/// What: no state, no spawn, the rest unchanged; the script's own line on
/// stderr (`model-compare` is a file: `FileExistsError`). Test: this test.
#[test]
fn a_tick_that_cannot_write_starts_nothing() {
    arm(
        "post-fault-tick-file",
        "pending-answers-post-tool",
        &FakeEffects::default(),
        // `os.makedirs(exist_ok=True)` on a file.
        Some("model_cases tick not started: FileExistsError(17, 'File exists')\n"),
    );
}

/// Why: the ledger may refuse the ack's write.
/// What: the context carries `REMINDERS: check failed (...)` and the ledger
/// is unchanged. Test: this test.
#[test]
fn a_failed_ack_write_is_named_in_the_context() {
    arm(
        "prompt-fault-ledger-lock-dir",
        "pending-answers-prompt",
        &FakeEffects::default(),
        Some("hooks: live: reminders: "),
    );
}

/// Why: an owner `ack` must reach the live ledger, as `il_remind.ack` does.
/// What: `remind_done` is committed (state, log) and the context names it.
/// Test: this test.
#[test]
fn an_owner_ack_writes_remind_done_to_the_live_ledger() {
    let run = arm(
        "prompt-owner-ack",
        "pending-answers-prompt",
        &FakeEffects::default(),
        None,
    );
    let log = run.writes["local/il/.trusty-mpm/datg/log.jsonl"]
        .clone()
        .expect("log");
    assert!(log.contains("reminder #1 acked"), "{log}");
}

/// Why: the ledger apply of a valid block runs in Python and can fail.
/// What: the block is handed to the apply once; its failure is a stderr line
/// and the decision and files are the Python's. Test: this test.
#[test]
fn a_failed_apply_keeps_the_decision_and_names_it() {
    let fx = FakeEffects {
        apply: Err("boom".into()),
        ..FakeEffects::default()
    };
    let run = arm(
        "stop-poll-valid-block",
        "ilio-stop",
        &fx,
        Some("ilio-stop: apply failed: boom"),
    );
    assert_eq!(run.seen.applied.len(), 1);
}

/// Why: criterion 1: the router writes live by default, a parity or test run
/// can ask for the shadow, and the named verbs never write live.
/// What: the post-tool case routed with no knob writes the dedupe state in
/// `inbox/` and starts the tick; with `ARCHITECT_HOOKS_WRITES=shadow`, and
/// through the `pending-hook-dedupe` verb, it writes only under
/// `local/shadow/hooks` and starts nothing; a bad value is the shadow and a
/// stderr line. Test: this test.
#[test]
fn the_router_writes_live_and_the_verbs_write_the_shadow() {
    let g = golden();
    let c = case(&g, "post-tool");
    let shadow_only = |run: &Run, how: &str| {
        assert!(
            run.writes
                .keys()
                .all(|k| k.starts_with("local/shadow/hooks/")),
            "{how}: {:?}",
            run.writes.keys()
        );
        assert!(!run.writes.is_empty(), "{how}: nothing written");
        assert!(run.seen.spawned.is_empty(), "{how}: spawned");
    };
    let (_d, w) = world(&g, c);
    let live = routed_with(&g, c, &w, &load(Some(&w)).0, &FakeEffects::default(), &[]);
    assert!(live.writes.contains_key("inbox/pending-hook-state.json"));
    assert_eq!(live.seen.spawned.len(), 1);

    for (value, warn) in [("shadow", false), ("Live", true)] {
        let (_d, w) = world(&g, c);
        let fx = FakeEffects::default();
        let run = routed_with(
            &g,
            c,
            &w,
            &load(Some(&w)).0,
            &fx,
            &[("ARCHITECT_HOOKS_WRITES", value)],
        );
        shadow_only(&run, value);
        assert_eq!(
            run.out.stderr.contains("ARCHITECT_HOOKS_WRITES=Live"),
            warn,
            "{value}"
        );
    }

    let (_d, w) = world(&g, c);
    let before = hooks_support::tree(&w);
    let fx = FakeEffects::default();
    let vars: Vec<(String, String)> = [("ARCHITECT_HOOKS_SOURCES", "live")]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .chain(
            g["env"]
                .as_object()
                .expect("env")
                .iter()
                .map(|(k, v)| (k.clone(), fill(v.as_str().expect("env value"), &w))),
        )
        .collect();
    let env = move |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let deps = cli::Deps {
        env: &env,
        cwd: &w,
        checkout: Some(&w),
        clock: Arc::new(FakeClock::new(g["now"].as_f64().expect("now"))),
        pane_session: &|_| Some("tm-architect".to_owned()),
        effects: &fx,
    };
    let stdin = fill(text(c, "stdin"), &w);
    let out = cli::run(&["pending-hook-dedupe".to_owned()], stdin.as_bytes(), &deps);
    assert!(
        !out.stdout.is_empty(),
        "verb printed nothing: {}",
        out.stderr
    );
    let run = Run {
        out,
        writes: hooks_support::changed(&before, &hooks_support::tree(&w)),
        seen: fx.take(),
    };
    shadow_only(&run, "verb");
}
