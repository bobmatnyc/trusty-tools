//! #12301 wire-3: one failed ledger step never stops the others.
//!
//! A live cycle over a tempdir root whose Intent Ledger `state.json` is
//! corrupt (bad shape) and whose share queue holds one request. The cycle must
//! finish, keep the share alert, run the steps after the failed one (the
//! factory step stamps its check, the dream raises its alert), raise one
//! `ledger_shim` failing alert naming `reminder`, and leave the corrupt ledger
//! as it was.

mod cycle_support;

use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use trusty_architect::FakeClock;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{PollSession, Runner, load_state};

/// 2026-12-01T12:00:00Z.
const NOW: f64 = 1_796_126_400.0;

/// Every child exits 0 with no output.
struct Quiet;

impl Subprocess for Quiet {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Ok(1)
    }
    fn output(&self, _: &[String], _: Duration) -> io::Result<ChildOutput> {
        Ok(ChildOutput {
            code: Some(0),
            ..ChildOutput::default()
        })
    }
}

#[test]
fn failed_rust_step_alerts_and_the_cycle_goes_on() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    let meta = root.join("local/owner-queue/meta");
    fs::create_dir_all(&meta)?;
    fs::write(meta.join("settings.json"), r#"{"version": 1, "tz": "UTC"}"#)?;
    let queue = "{\"id\": \"sr-1\", \"target\": \"slack\", \"mb_id\": \"MB0001\", \
                 \"title\": \"First brief\", \"status\": \"queued\"}\n";
    fs::write(env.config.inbox.join("share-requests.jsonl"), queue)?;
    let il = root.join("local/il/.trusty-mpm/datg");
    fs::create_dir_all(&il)?;
    let corrupt = "{\"code\": \"ab\"}";
    fs::write(il.join("state.json"), corrupt)?;

    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(NOW);
    let steps = ScriptSteps::new(&Quiet, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(&env.config, false, NOW);
    let summary = runner.run_once(&mut session)?;
    let has = |kind: &str, fp: &str| {
        summary
            .new
            .iter()
            .any(|a| a.kind == kind && a.fingerprint == fp)
    };
    assert!(has("share_request", "sr-1"), "{:#?}", summary.new);
    assert!(has("dream", "dream|2026-12-01"), "{:#?}", summary.new);
    let shim: Vec<_> = summary
        .new
        .iter()
        .filter(|a| a.kind == "ledger_shim")
        .collect();
    let failed: Vec<_> = shim
        .iter()
        .filter(|a| a.fingerprint.contains("reminder"))
        .collect();
    assert_eq!(
        failed.len(),
        1,
        "one failing alert names the step: {shim:#?}"
    );
    assert!(
        !shim.iter().any(|a| a.fingerprint.contains("share_request")),
        "the share step did not fail: {shim:#?}"
    );
    assert!(failed[0].detail.contains("reminder failed"), "{failed:#?}");
    assert!(failed[0].detail.contains("DatgError"), "{failed:#?}");
    assert_eq!(fs::read_to_string(il.join("state.json"))?, corrupt);
    assert!(
        !il.join("log.jsonl").exists(),
        "the failed step wrote nothing"
    );
    let stamp = fs::read_to_string(env.config.inbox.join("factory-check.json"))?;
    let stamp: serde_json::Value = serde_json::from_str(&stamp)?;
    assert_eq!(stamp["ts"], NOW, "the steps after it still ran");
    let (state, err) = load_state(&env.state_path());
    assert!(err.is_none(), "{err:?}");
    assert_eq!(
        state.other["dream"],
        serde_json::json!({"last": "2026-12-01"})
    );
    assert!(
        state.other["push"]
            .as_object()
            .is_some_and(|p| p.keys().any(|k| k.contains("reminder"))),
        "the failure is in the failing set: {:?}",
        state.other.get("push")
    );
    Ok(())
}
