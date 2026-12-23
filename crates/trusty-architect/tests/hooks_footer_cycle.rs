//! The dashboard footer on every tenth non-owner il-block turn.
//!
//! Why: an il-block reply is exempt from the footer check, so the owner
//! asked for the footer on every tenth non-owner il-block turn, counted in
//! a file that survives a restart, and failing open on a bad counter.
//! What: each test runs `dash_footer_stop::run` over a temporary transcript
//! with [`Context::cycle`] pointing at a counter file, one fresh context per
//! turn as a restarted hook process would build it.

use std::path::Path;

use serde_json::Value;
use trusty_architect::dashboard::pydb::FooterLineError;
use trusty_architect::hooks::dash_footer_stop::{Context, MISSING, run};
use trusty_architect::hooks::footer_cycle::EVERY;
use trusty_architect::hooks::{HookError, Outcome};

const FOOTER: &str = "Dashboard: [local](http://127.0.0.1:7890/) \u{2014} 1 decisions, 0 blockers";
const POLL: &str = "[poll 11:20Z] queue quiet";
const OWNER: &str = "how is the build today?";
const IL_REPLY: &str = "Queue checked.\n```il\ntask: fx-T01\ndone: read the queue\n```\n";

fn user(prompt: &str) -> String {
    serde_json::json!({"type": "user", "message": {"role": "user", "content": prompt}}).to_string()
}

fn reply(text: &str) -> String {
    serde_json::json!({"type": "assistant", "message": {"role": "assistant",
        "content": [{"type": "text", "text": text}]}})
    .to_string()
}

/// A transcript of one turn, its path as the payload names it.
fn transcript(dir: &Path, prompt: &str, text: &str) -> String {
    let p = dir.join("t.jsonl");
    std::fs::write(&p, format!("{}\n{}\n", user(prompt), reply(text))).expect("write");
    p.to_string_lossy().into_owned()
}

fn payload(path: &str) -> String {
    serde_json::json!({ "transcript_path": path }).to_string()
}

/// One Stop run with the counter at `state`.
fn stop(
    dir: &Path,
    stdin: &str,
    state: Option<&Path>,
    footer: &dyn Fn() -> Result<String, FooterLineError>,
) -> Outcome {
    let env = |_: &str| None;
    let ctx = Context {
        env: &env,
        cwd: dir,
        owner_name: "Ann",
        footer,
        cycle: state,
    };
    run(stdin.as_bytes(), &ctx)
}

fn ok_footer() -> Result<String, FooterLineError> {
    Ok(FOOTER.to_owned())
}

/// The stored count, or `None` for a missing or unparsable file.
fn count(state: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(state).ok()?;
    serde_json::from_str::<Value>(&text).ok()?["n"].as_u64()
}

fn assert_silent(out: &Outcome, what: &str) {
    assert_eq!(out.stdout, "", "{what}: printed");
    assert_eq!(out.exit, 0, "{what}: exit");
    assert!(out.error.is_none(), "{what}: {:?}", out.error);
}

/// Why: the owner's request: the footer reaches the owner on the tenth
/// non-owner il-block turn, and the count restarts.
/// What: eleven poll turns ending in an il block, a fresh context each:
/// 1-9 print nothing, 10 prints `{"systemMessage": <footer>}` and no
/// block, 11 prints nothing; the file reads 9, then 0, then 1.
/// Test: this test.
#[test]
fn the_footer_is_delivered_on_every_tenth_non_owner_il_turn() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let state = d.join("local/meta/footer-cycle.json");
    let stdin = payload(&transcript(d, POLL, IL_REPLY));
    for turn in 1..=EVERY + 1 {
        let out = stop(d, &stdin, Some(&state), &ok_footer);
        if turn == EVERY {
            assert!(out.error.is_none(), "turn {turn}: {:?}", out.error);
            let v: Value = serde_json::from_str(&out.stdout).expect("json");
            assert_eq!(v["systemMessage"], FOOTER, "turn {turn}");
            assert!(v.get("decision").is_none(), "turn {turn} blocked: {v}");
            assert_eq!(count(&state), Some(0), "turn {turn}: not reset");
        } else {
            assert_silent(&out, &format!("turn {turn}"));
            assert_eq!(count(&state), Some(turn % EVERY), "turn {turn}");
        }
        assert!(out.warning.is_none(), "turn {turn}: {:?}", out.warning);
    }
}

/// Why: a corrupt counter must never block a turn or panic.
/// What: each corrupt shape (not JSON, not UTF-8, no integer `n`, `n` out
/// of range) prints nothing, warns, and leaves the count at 1 (reset to 0,
/// then this turn). A counter path that is a directory cannot be read or
/// written: silent, a warning, no panic.
/// Test: this test.
#[test]
fn a_corrupt_counter_resets_to_zero_and_never_blocks() {
    let bad: [&[u8]; 7] = [
        b"not json",
        b"",
        b"\xff\xfe",
        b"[]",
        b"{\"n\": \"7\"}",
        b"{\"n\": -3}",
        b"{\"n\": 57}",
    ];
    for body in bad {
        let dir = tempfile::tempdir().expect("tmp");
        let d = dir.path();
        let state = d.join("footer-cycle.json");
        std::fs::write(&state, body).expect("seed");
        let stdin = payload(&transcript(d, POLL, IL_REPLY));
        let out = stop(d, &stdin, Some(&state), &ok_footer);
        let what = String::from_utf8_lossy(body).into_owned();
        assert_silent(&out, &what);
        assert!(out.warning.is_some(), "{what}: no warning");
        assert_eq!(count(&state), Some(1), "{what}: not reset");
    }
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let state = d.join("footer-cycle.json");
    std::fs::create_dir(&state).expect("dir");
    let stdin = payload(&transcript(d, POLL, IL_REPLY));
    let out = stop(d, &stdin, Some(&state), &ok_footer);
    assert_silent(&out, "a directory");
    assert!(out.warning.is_some(), "a directory: no warning");
}

/// Why: the first run on a checkout has no counter file or `local/meta`.
/// What: the missing file counts as 0: silent, no warning, and the file
/// is created reading 1.
/// Test: this test.
#[test]
fn a_missing_counter_starts_at_zero() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let state = d.join("local/meta/footer-cycle.json");
    let stdin = payload(&transcript(d, POLL, IL_REPLY));
    let out = stop(d, &stdin, Some(&state), &ok_footer);
    assert_silent(&out, "missing");
    assert!(out.warning.is_none(), "{:?}", out.warning);
    assert_eq!(count(&state), Some(1));
}

/// Why: the fail-open check: a footer that cannot be built on the tenth
/// turn must not block, and must not lose the delivery.
/// What: with the counter at 9 and the footer source failing, the run
/// prints nothing and names a footer error; the count stays 9, and the next
/// turn with a working footer delivers. The pre-change hook passed this
/// turn with no error, so the error assertion fails against it.
/// Test: this test.
#[test]
fn a_footer_error_on_the_tenth_turn_fails_open_and_retries() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let state = d.join("footer-cycle.json");
    std::fs::write(&state, format!("{{\"n\": {}}}\n", EVERY - 1)).expect("seed");
    let stdin = payload(&transcript(d, POLL, IL_REPLY));
    let broken = || Err(FooterLineError("store root not readable".into()));
    let out = stop(d, &stdin, Some(&state), &broken);
    assert_eq!(out.stdout, "");
    assert_eq!(out.exit, 0);
    assert!(
        matches!(out.error, Some(HookError::Footer(_))),
        "{:?}",
        out.error
    );
    assert_eq!(count(&state), Some(EVERY - 1));
    let out = stop(d, &stdin, Some(&state), &ok_footer);
    let v: Value = serde_json::from_str(&out.stdout).expect("json");
    assert_eq!(v["systemMessage"], FOOTER);
    assert_eq!(count(&state), Some(0));
}

/// Why: the owner's own replies keep today's behavior.
/// What: with the counter at 9, an owner turn ending in an il block prints
/// nothing and leaves the count at 9; an owner prose reply with no footer
/// prints the same block as with the cycle off.
/// Test: this test.
#[test]
fn owner_replies_are_unchanged_by_the_cycle() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let state = d.join("footer-cycle.json");
    std::fs::write(&state, format!("{{\"n\": {}}}\n", EVERY - 1)).expect("seed");
    let il = payload(&transcript(d, OWNER, IL_REPLY));
    let off = stop(d, &il, None, &ok_footer);
    let on = stop(d, &il, Some(&state), &ok_footer);
    assert_silent(&on, "owner il block");
    assert_eq!(on, off);
    assert_eq!(count(&state), Some(EVERY - 1));
    let prose = payload(&transcript(d, OWNER, "It is green."));
    let off = stop(d, &prose, None, &ok_footer);
    let on = stop(d, &prose, Some(&state), &ok_footer);
    assert_eq!(on, off);
    let v: Value = serde_json::from_str(&on.stdout).expect("json");
    assert_eq!(v["reason"], format!("{MISSING}{FOOTER}"));
    assert_eq!(count(&state), Some(EVERY - 1));
}

/// Why: a forced continuation and a subagent's Stop are never counted.
/// What: with the counter at 9, a non-owner il-block turn with
/// `stop_hook_active` or `agent_id` prints nothing and leaves the count.
/// Test: this test.
#[test]
fn stop_hook_active_and_subagents_are_silent() {
    let dir = tempfile::tempdir().expect("tmp");
    let d = dir.path();
    let state = d.join("footer-cycle.json");
    std::fs::write(&state, format!("{{\"n\": {}}}\n", EVERY - 1)).expect("seed");
    let path = transcript(d, POLL, IL_REPLY);
    for (what, stdin) in [
        (
            "stop_hook_active",
            serde_json::json!({"transcript_path": path, "stop_hook_active": true}),
        ),
        (
            "subagent",
            serde_json::json!({"transcript_path": path, "agent_id": "a1"}),
        ),
    ] {
        let out = stop(d, &stdin.to_string(), Some(&state), &ok_footer);
        assert_silent(&out, what);
        assert_eq!(count(&state), Some(EVERY - 1), "{what}");
    }
}
