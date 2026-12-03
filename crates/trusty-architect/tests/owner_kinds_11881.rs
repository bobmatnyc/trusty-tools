//! #11881: the scheduler raises the six owner kinds window 8 counted apart
//! (`owner_feedback`, `owner_unpark_due`, `owner_command`,
//! `owner_interactive`, `owner_effort`, `steer`) as `fleet-poll.py` does.
//!
//! The feedback, unpark, interactive and item-steer fixtures follow the
//! shape of rows the live poller wrote to `inbox/alerts.jsonl` (fingerprint
//! and display); their texts are synthetic. The command, effort and IL-steer
//! documents come from `tests/fixtures/dashboard/pending/cases.json`
//! (`sessions_efforts_il_steers`). Each test is red on fed7d546fc, which had
//! no step for these kinds.

mod cycle_support;

use std::fs;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use serde_json::{Value, json};
use trusty_architect::poller::{PollSession, PollState};
use trusty_architect::{Clock, FakeClock, ScriptedTmux};

/// 2026-12-01T14:00:33Z, the live row's time for the `Tgi` unpark.
const NOW: f64 = 1_796_133_633.0;

/// Writes `doc` as `<root>/local/owner-queue/<coll>/<id>.json` (dir format).
fn put(env: &Env, coll: &str, id: &str, doc: &Value) -> TestResult {
    let dir = env.root().join("local/owner-queue").join(coll);
    fs::create_dir_all(&dir)?;
    let text = serde_json::to_string_pretty(doc)? + "\n";
    fs::write(dir.join(format!("{id}.json")), text)?;
    Ok(())
}

/// `(fingerprint, detail, display)` of each `kind` row in `alerts.jsonl`.
fn rows(env: &Env, kind: &str) -> TestResult<Vec<(String, String, String)>> {
    let path = env.root().join("inbox/alerts.jsonl");
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut out = Vec::new();
    for line in text.lines() {
        let v: Value = serde_json::from_str(line)?;
        if v["kind"] == kind {
            let s = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
            assert_eq!((s("session"), s("pane")), (String::new(), String::new()));
            out.push((s("fingerprint"), s("detail"), s("display")));
        }
    }
    Ok(out)
}

/// The fingerprints of `kind` rows, in file order.
fn fps(env: &Env, kind: &str) -> TestResult<Vec<String>> {
    Ok(rows(env, kind)?.into_iter().map(|r| r.0).collect())
}

/// Whether the saved dedup state holds the `kind` key for `fp`.
fn kept(env: &Env, kind: &str, fp: &str) -> TestResult<bool> {
    let state = fs::read_to_string(env.state_path())?;
    Ok(state.contains(&format!("||{kind}|{fp}")))
}

/// One fleet, one clock, one session: runs cycles a minute apart.
struct Cycles {
    tmux: ScriptedTmux,
    clock: FakeClock,
    session: PollSession,
}

impl Cycles {
    fn new() -> Self {
        Self {
            tmux: fleet(&[("tm-active", "%11", "2.1.283")], &screen(10)),
            clock: FakeClock::new(NOW),
            session: PollSession::new(PollState::default()),
        }
    }

    fn run(&mut self, env: &Env) -> TestResult {
        env.runner(&self.tmux, &self.clock, &QuietHost)
            .run_once(&mut self.session)?;
        self.clock.sleep(Duration::from_secs(60));
        Ok(())
    }
}

const T07_AT: &str = "2026-10-09T13:29:31.870Z";
const BPX_AT: &str = "2026-11-26T19:26:56.943Z";
const TA8_AT: &str = "2026-11-12T16:33:21.410Z";
const TGI_UNTIL: &str = "2026-12-01T14:00:00Z";
/// Synthetic, at most 80 characters, so `short` leaves it whole.
const TA8_TEXT: &str =
    "I want the demo checklist as a local browser page so I can sort it by hand.";
/// Synthetic, over 80 characters: the display keeps the first 77 and `...`.
const BPX_TITLE: &str = "Sample session: pick any one open question from the example list, then say which one to take up next.";

fn feedback(status: &str) -> Value {
    json!({"status": "done", "title": "T07",
           "feedback": {"status": status, "at": T07_AT, "note": "Status?", "to": "task"}})
}

fn parked(until: Option<&str>) -> Value {
    match until {
        Some(u) => json!({"status": "open", "title": "Tgi",
                          "parked": {"at": "2026-11-30T14:00:00Z", "until": u}}),
        None => json!({"status": "open", "title": "Tgi"}),
    }
}

fn interactive(status: &str) -> Value {
    json!({"status": status, "answered_at": BPX_AT, "title": BPX_TITLE})
}

fn item_steer(relayed: bool) -> Value {
    let mut s = json!({"text": TA8_TEXT, "at": TA8_AT});
    if relayed {
        s["relayed_at"] = json!("2026-11-12T16:40:00Z");
    }
    json!({"status": "open", "title": "Ta8", "steer_requests": [s]})
}

fn effort(status: &str) -> Value {
    json!({"status": status, "goal": "G01", "direction": "more", "bias_after": 2, "at": "2026-10-11"})
}

fn il_steer(status: &str) -> Value {
    json!({"status": status, "text": "focus on tests", "task": "T9", "session": "alpha",
           "at": "2026-10-11T02:00Z"})
}

fn ask(status: &str) -> Value {
    json!({"status": status, "text": "Add a nightly backup check", "ask_type": "task",
           "by": "", "filed_as": "T42", "dash": "S01", "at": "2026-11-20T10:00:00Z"})
}

fn command(status: &str) -> Value {
    json!({"name": "alpha",
           "command": {"status": status, "type": "activate", "text": "go", "at": "2026-10-11T00:00Z"}})
}

/// Writes every fixture, each pending (`open`) or relayed/cleared.
fn seed(env: &Env, open: bool) -> TestResult {
    let pick = |a: &'static str, b: &'static str| if open { a } else { b };
    put(env, "items", "T07", &feedback(pick("new", "seen")))?;
    put(env, "items", "Tgi", &parked(open.then_some(TGI_UNTIL)))?;
    put(
        env,
        "items",
        "Bpx",
        &interactive(pick("interactive", "done")),
    )?;
    put(env, "items", "Ta8", &item_steer(!open))?;
    put(env, "effort_tunes", "E02", &effort(pick("new", "applied")))?;
    put(env, "il_steers", "L02", &il_steer(pick("new", "relayed")))?;
    put(env, "il_steers", "L05", &ask(pick("new", "filed")))?;
    put(env, "sessions", "S0a", &command(pick("new", "applied")))?;
    Ok(())
}

/// The expected `(kind, fingerprint, detail, display)` of each fixture.
fn expected() -> Vec<(&'static str, String, String, String)> {
    let row = |k, f: &str, d: &str, s: &str| (k, f.to_owned(), d.to_owned(), s.to_owned());
    vec![
        row(
            "owner_feedback",
            &format!("T07@{T07_AT}"),
            "feedback on T07",
            "[owner] feedback on T07: should be Architect task \u{2014} Status?",
        ),
        row(
            "owner_unpark_due",
            &format!("Tgi@{TGI_UNTIL}"),
            "parked Tgi is due",
            "[owner] parked Tgi is due: 0 updates since parked",
        ),
        row(
            "owner_command",
            "S0a@2026-10-11T00:00Z",
            "activate alpha",
            "[owner] activate alpha (S0a): go",
        ),
        row(
            "owner_interactive",
            &format!("Bpx@{BPX_AT}"),
            "Bpx interactive",
            "[owner] INTERACTIVE: Bpx Sample session: pick any one open question from the example list, then say wh...",
        ),
        row(
            "owner_effort",
            "E02@2026-10-11",
            "G01 effort more (bias +2)",
            "[owner] G01 effort more (bias +2) ?",
        ),
    ]
}

/// The expected `steer` rows: the item steer, the IL steer, the page ask.
fn expected_steers() -> Vec<(String, String, String)> {
    vec![
        (
            format!("Ta8@{TA8_AT}"),
            "steer for Ta8".to_owned(),
            format!("[dashboard]: steer for Ta8: {TA8_TEXT}"),
        ),
        (
            "L02@2026-10-11T02:00Z".to_owned(),
            "steer for T9 (alpha)".to_owned(),
            "[dashboard]: steer for T9 (alpha): focus on tests".to_owned(),
        ),
        (
            "L05@2026-11-20T10:00:00Z".to_owned(),
            "task T42 added from the dashboard".to_owned(),
            "[dashboard]: owner added task T42 (dashboard S01): Add a nightly backup check; \
             already filed, do not re-file; set il_steers L05 status filed"
                .to_owned(),
        ),
    ]
}

/// Each kind raises the poller's fingerprint, detail and display once; an
/// unchanged store adds no duplicate; a relayed or cleared one drops its key.
#[test]
fn owner_kinds_raise_with_the_poller_fingerprints() -> TestResult {
    let env = Env::new(&[])?;
    seed(&env, true)?;
    let mut c = Cycles::new();
    c.run(&env)?;
    for (kind, fp, detail, display) in expected() {
        let got = rows(&env, kind)?;
        assert_eq!(got, [(fp, detail, display)], "{kind}: {}", env.log());
    }
    assert_eq!(rows(&env, "steer")?, expected_steers(), "{}", env.log());
    // A second cycle on the unchanged store adds nothing.
    c.run(&env)?;
    for (kind, fp, ..) in expected() {
        assert_eq!(fps(&env, kind)?, [fp.as_str()], "{kind}");
        assert!(kept(&env, kind, &fp)?, "{kind} key held while pending");
    }
    assert_eq!(fps(&env, "steer")?.len(), 3);
    // Relayed or cleared: no new row, and the key drops.
    seed(&env, false)?;
    c.run(&env)?;
    for (kind, fp, ..) in expected() {
        assert_eq!(fps(&env, kind)?, [fp.as_str()], "{kind}");
        assert!(!kept(&env, kind, &fp)?, "{kind} key dropped once cleared");
    }
    for (fp, ..) in expected_steers() {
        assert!(!kept(&env, "steer", &fp)?, "steer {fp} key dropped");
    }
    assert_eq!(fps(&env, "steer")?.len(), 3);
    Ok(())
}

/// `owner_command_alerts`'s `what`, `who` and the ` (<id>)` that park and
/// restart leave out, one session command per type.
#[test]
fn owner_command_types_build_the_poller_displays() -> TestResult {
    let env = Env::new(&[])?;
    let cases = [
        // (id, command doc, detail, display)
        (
            "S0a",
            json!({"name": "alpha", "command": {"status": "new", "type": "activate", "text": "go", "at": "2026-10-11T00:00Z"}}),
            "activate alpha",
            "[owner] activate alpha (S0a): go",
        ),
        (
            "S0b",
            json!({"name": "beta", "command": {"status": "new", "type": "park", "note": "pause it", "text": "ignored", "at": "2026-10-11T01:00Z", "goal": "G01"}}),
            "park beta",
            "[owner] park beta: pause it",
        ),
        (
            "S0c",
            json!({"command": {"status": "new", "type": "restart"}}),
            "restart S0c",
            "[owner] restart S0c",
        ),
        (
            "S0e",
            json!({"name": "gamma", "command": {"status": "new", "type": "prioritize", "goal": "G07", "note": "first", "at": "2026-10-11T03:00Z"}}),
            "prioritize G07 gamma",
            "[owner] prioritize G07 gamma (S0e): first",
        ),
    ];
    for (id, doc, ..) in &cases {
        put(&env, "sessions", id, doc)?;
    }
    // An applied command raises nothing.
    put(
        &env,
        "sessions",
        "S0d",
        &json!({"name": "delta", "command": {"status": "applied", "type": "park"}}),
    )?;
    let mut c = Cycles::new();
    c.run(&env)?;
    let got = rows(&env, "owner_command")?;
    let want: Vec<(String, String, String)> = cases
        .iter()
        .map(|(id, doc, detail, display)| {
            let at = doc["command"]["at"].as_str().unwrap_or_default();
            (
                format!("{id}@{at}"),
                (*detail).to_owned(),
                (*display).to_owned(),
            )
        })
        .collect();
    assert_eq!(got, want, "{}", env.log());
    Ok(())
}

/// A sessions document that does not parse fails the kinds' read: it logs
/// `owner kinds ERROR`, raises no error alert, keeps the six kinds' keys so
/// the next good read raises no duplicate, and leaves `owner_answer` alone.
#[test]
fn failed_kinds_read_keeps_their_keys_and_spares_owner_answer() -> TestResult {
    let env = Env::new(&[])?;
    put(&env, "items", "T07", &feedback("new"))?;
    put(&env, "sessions", "S0a", &command("new"))?;
    let mut c = Cycles::new();
    c.run(&env)?;
    assert_eq!(fps(&env, "owner_feedback")?.len(), 1, "{}", env.log());
    assert_eq!(fps(&env, "owner_command")?.len(), 1, "{}", env.log());
    fs::write(
        env.root().join("local/owner-queue/sessions/S0a.json"),
        "{ torn",
    )?;
    let answered = json!({"status": "answered", "answer": "Option A",
                          "answered_at": "2026-11-18T15:53:00Z", "version": 1});
    put(&env, "items", "D97", &answered)?;
    c.run(&env)?;
    assert!(env.log().contains("owner kinds ERROR"), "{}", env.log());
    assert!(fps(&env, "owner_answer_error")?.is_empty());
    assert_eq!(
        fps(&env, "owner_answer")?,
        ["D97@2026-11-18T15:53:00Z"],
        "{}",
        env.log()
    );
    assert!(kept(&env, "owner_feedback", &format!("T07@{T07_AT}"))?);
    assert!(kept(&env, "owner_command", "S0a@2026-10-11T00:00Z")?);
    put(&env, "sessions", "S0a", &command("new"))?;
    c.run(&env)?;
    assert_eq!(fps(&env, "owner_feedback")?.len(), 1, "{}", env.log());
    assert_eq!(fps(&env, "owner_command")?.len(), 1, "{}", env.log());
    Ok(())
}
