//! #11826: the poll cycle's `effort` step, against `fleet-poll.py`'s
//! `effort_alerts` (decide only: no keys, no state written).
//!
//! The expected alerts are what the deployed Python builds for the same
//! session list, ledger and `inbox/effort-state.json`:
//! `alert("effort", "<session>|<level>|<reset>", "set /effort <level>:
//! <reason>; run scripts/effort-send.sh <session> <level>", <session>)`.
//! Every path lives under a tempdir; tmux is scripted.

mod cycle_support;

use std::fs;
use std::path::PathBuf;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use trusty_architect::ScriptedTmux;
use trusty_architect::classify::Alert;
use trusty_architect::poller::steps::usage::RecordingProbe;
use trusty_architect::poller::{Collected, PollState, Sensors, TranscriptCtx, collect};

/// 2025-10-12T17:41:00Z.
const NOW: f64 = 1_760_290_860.0;
const RESET: &str = "2025-10-15T00:00:00Z";

fn ledger_row(pctwk: u32) -> String {
    format!(
        "{{\"ts\": \"2025-10-12T17:30:00Z\", \"account\": \"acct-x\", \"pct5h\": 10, \
         \"pctwk\": {pctwk}, \"resetwk\": \"{RESET}\", \"source\": \"manual\"}}\n"
    )
}

/// `<root>/inbox/effort-state.json`: the governor's default state path.
fn state_file(env: &Env) -> PathBuf {
    env.root().join("inbox").join("effort-state.json")
}

/// Writes the ledger (`None`: no file) and the state (`None`: no file).
fn seed(env: &Env, ledger: Option<&[u8]>, state: Option<&str>) -> TestResult {
    if let Some(body) = ledger {
        let path = &env.config.usage.ledger;
        fs::create_dir_all(path.parent().ok_or("ledger has no parent")?)?;
        fs::write(path, body)?;
    }
    if let Some(body) = state {
        fs::write(state_file(env), body)?;
    }
    Ok(())
}

fn cycle(env: &Env, tmux: &ScriptedTmux, dry_run: bool) -> TestResult<Collected> {
    let sensors = Sensors {
        tmux,
        probe: &QuietHost,
        config: &env.config,
        usage_probe: &RecordingProbe::default(),
        dry_run,
        relauncher: None,
        steps: None,
        pusher: None,
    };
    let found = collect(
        sensors,
        &mut TranscriptCtx::default(),
        &mut PollState::default(),
        NOW,
    )
    .map_err(|e| format!("{e:?}"))?;
    Ok(found)
}

fn effort(found: &Collected) -> Vec<&Alert> {
    found.new.iter().filter(|a| a.kind == "effort").collect()
}

fn two_sessions() -> ScriptedTmux {
    fleet(
        &[("tm-a", "%1", "claude"), ("tm-b", "%2", "claude")],
        &screen(30),
    )
}

/// `(session, fingerprint, detail)` the Python raises.
fn expected(session: &str, level: &str, reason: &str, reset: &str) -> (String, String, String) {
    (
        session.to_owned(),
        format!("{session}|{level}|{reset}"),
        format!("set /effort {level}: {reason}; run scripts/effort-send.sh {session} {level}"),
    )
}

fn assert_alerts(got: &[&Alert], want: &[(String, String, String)]) {
    let keys: Vec<(String, String, String)> = got
        .iter()
        .map(|a| (a.session.clone(), a.fingerprint.clone(), a.detail.clone()))
        .collect();
    assert_eq!(keys, want);
    for a in got {
        assert_eq!(a.pane, "", "the Python raises effort with no pane");
        assert_eq!(a.display, format!("[{}]: effort: {}", a.session, a.detail));
    }
}

#[test]
fn effort_alerts_match_python_for_a_lower_and_a_restore() -> TestResult {
    // Over 90%: tm-a is lowered; tm-b is already at medium (no change).
    let env = Env::new(&[])?;
    let lowered = format!(
        "{{\"sessions\": {{\"tm-b\": {{\"level\": \"medium\", \"at\": \"2025-10-12T09:00:00Z\", \
         \"account\": \"acct-x\", \"reset\": \"{RESET}\"}}}}}}"
    );
    seed(&env, Some(ledger_row(92).as_bytes()), Some(&lowered))?;
    let found = cycle(&env, &two_sessions(), false)?;
    let want = [expected("tm-a", "medium", "acct-x at 92%", RESET)];
    assert_alerts(&effort(&found), &want);

    // Under 90%: only the session the governor lowered is restored, keyed on
    // the reset the state recorded.
    let env = Env::new(&[])?;
    let old = "{\"sessions\": {\"tm-b\": {\"level\": \"low\", \"at\": \"2025-10-07T09:00:00Z\", \
               \"account\": \"acct-x\", \"reset\": \"2025-10-08T00:00:00Z\"}}}";
    seed(&env, Some(ledger_row(50).as_bytes()), Some(old))?;
    let found = cycle(&env, &two_sessions(), false)?;
    let reason = "window reset, reading 50% under 90%";
    let want = [expected("tm-b", "auto", reason, "2025-10-08T00:00:00Z")];
    assert_alerts(&effort(&found), &want);
    Ok(())
}

#[test]
fn effort_alerts_are_raised_in_a_dry_run_and_a_shadow() -> TestResult {
    for shadow in [false, true] {
        let mut env = Env::new(&[])?;
        env.config.shadow = shadow;
        seed(&env, Some(ledger_row(96).as_bytes()), None)?;
        let found = cycle(&env, &two_sessions(), true)?;
        let want = [
            expected("tm-a", "low", "acct-x at 96%", RESET),
            expected("tm-b", "low", "acct-x at 96%", RESET),
        ];
        assert_alerts(&effort(&found), &want);
    }
    Ok(())
}

#[test]
fn effort_step_never_writes_state_or_sends_keys() -> TestResult {
    for dry_run in [false, true] {
        let env = Env::new(&[])?;
        let body = "{\"sessions\": {}}";
        seed(&env, Some(ledger_row(92).as_bytes()), Some(body))?;
        let before = fs::metadata(state_file(&env))?.modified()?;
        let tmux = two_sessions();
        let found = cycle(&env, &tmux, dry_run)?;
        assert_eq!(effort(&found).len(), 2, "{:?}", found.new);
        assert_eq!(fs::read_to_string(state_file(&env))?, body);
        assert_eq!(fs::metadata(state_file(&env))?.modified()?, before);
        assert!(!env.root().join("inbox/effort-state.json.tmp").exists());
        assert!(tmux.sends().is_empty(), "{:?}", tmux.sends());
    }
    Ok(())
}

#[test]
fn an_effort_error_logs_one_line_and_the_cycle_continues() -> TestResult {
    // `mine.get(s)` on a list raises AttributeError in the Python.
    let row = ledger_row(92);
    let cases: [(&[u8], &str, &str); 2] = [
        (
            row.as_bytes(),
            "{\"sessions\": []}",
            "effort governor ERROR AttributeError: 'list' object has no attribute 'get'",
        ),
        // A ledger that is not UTF-8 raises UnicodeDecodeError in read_ledger.
        (b"\xff\xfe not text\n", "{}", "effort governor ERROR "),
    ];
    for (ledger, state, line) in cases {
        let env = Env::new(&[])?;
        seed(&env, Some(ledger), Some(state))?;
        let found = cycle(&env, &two_sessions(), false)?;
        assert!(effort(&found).is_empty(), "{:?}", found.new);
        let errors: Vec<&String> = found
            .log
            .iter()
            .filter(|l| l.starts_with("effort governor ERROR"))
            .collect();
        assert_eq!(errors.len(), 1, "{:?}", found.log);
        assert!(errors[0].starts_with(line), "{errors:?}");
        // A step after effort still ran: the host band alert.
        assert!(
            found.new.iter().any(|a| a.kind == "band"),
            "{:?}",
            found.new
        );
    }
    Ok(())
}

#[test]
fn missing_ledger_or_state_is_no_reading_or_no_state() -> TestResult {
    // No ledger: read_ledger answers [] and reading() None: no alerts, no error.
    let env = Env::new(&[])?;
    seed(&env, None, Some("{}"))?;
    let found = cycle(&env, &two_sessions(), false)?;
    assert!(effort(&found).is_empty());
    assert!(!found.log.iter().any(|l| l.contains("effort governor")));

    // No state (or a corrupt one): load_state answers {}, silently.
    for state in [None, Some("not json")] {
        let env = Env::new(&[])?;
        seed(&env, Some(ledger_row(92).as_bytes()), state)?;
        let found = cycle(&env, &two_sessions(), false)?;
        assert_eq!(effort(&found).len(), 2, "{:?}", found.new);
        assert!(
            !found.log.iter().any(|l| l.contains("effort")),
            "{:?}",
            found.log
        );
    }
    Ok(())
}
