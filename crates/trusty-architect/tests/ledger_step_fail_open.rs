//! #12301 wire-3: one failed ledger step never stops the others.
//!
//! A live cycle over a tempdir root whose Intent Ledger `state.json` is
//! corrupt (bad shape) and whose share queue holds one request. A fake
//! runner answers `fleet-poll-ledger.py` for the Python steps with one
//! `dream` alert. The cycle must finish, keep the share alert and the Python
//! step's alert, raise one `ledger_shim` failing alert naming `reminder`, and
//! leave the corrupt ledger as it was. This file uses only API the base
//! (`af099ea0bd`) has, so it builds there: at the base the shim is the only
//! ledger step, so there is no `share_request` alert and no `reminder`
//! failing alert, and `failed_rust_step_alerts_and_the_cycle_goes_on` fails.

mod cycle_support;

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::Path;
use std::time::Duration;

use cycle_support::{Env, QuietHost, TestResult, fleet, screen};
use trusty_architect::FakeClock;
use trusty_architect::poller::steps::scripts::{ChildOutput, ScriptSteps, Subprocess};
use trusty_architect::poller::{PollSession, Runner, load_state};

const OK_OUT: &str = r#"{"alerts": [{"ts": "2026-12-01T12:00:00Z", "session": "", "pane": "", "kind": "dream", "fingerprint": "dream|2026-12-01", "detail": "d", "display": "[dashboard]: dream pass due"}], "state": {"dream": {"last": "2026-12-01"}}}"#;

/// Answers the ledger script with [`OK_OUT`]; counts its runs.
#[derive(Default)]
struct FakeShim {
    shim_runs: RefCell<usize>,
}

impl Subprocess for FakeShim {
    fn spawn_detached(&self, _: &[String], _: Option<&Path>) -> io::Result<u32> {
        Ok(1)
    }
    fn output(&self, argv: &[String], _: Duration) -> io::Result<ChildOutput> {
        let shim = argv.iter().any(|a| a.ends_with("fleet-poll-ledger.py"));
        if shim {
            *self.shim_runs.borrow_mut() += 1;
        }
        Ok(ChildOutput {
            code: Some(0),
            stdout: if shim {
                OK_OUT.to_owned()
            } else {
                String::new()
            },
            stderr: String::new(),
        })
    }
}

#[test]
fn failed_rust_step_alerts_and_the_cycle_goes_on() -> TestResult {
    let env = Env::new(&[])?;
    let root = env.root();
    fs::create_dir_all(root.join("scripts"))?;
    fs::write(root.join("scripts/fleet-poll-ledger.py"), "")?;
    let queue = "{\"id\": \"sr-1\", \"target\": \"slack\", \"mb_id\": \"MB0001\", \
                 \"title\": \"First brief\", \"status\": \"queued\"}\n";
    fs::write(env.config.inbox.join("share-requests.jsonl"), queue)?;
    let il = root.join("local/il/.trusty-mpm/datg");
    fs::create_dir_all(&il)?;
    let corrupt = "{\"code\": \"ab\"}";
    fs::write(il.join("state.json"), corrupt)?;

    let tmux = fleet(&[("tm-a", "%2", "claude")], &screen(10));
    let clock = FakeClock::new(1_796_126_400.0);
    let fake = FakeShim::default();
    let steps = ScriptSteps::new(&fake, &env.config);
    let runner = Runner {
        steps: Some(&steps),
        ..env.runner(&tmux, &clock, &QuietHost)
    };
    let (mut session, _) = PollSession::load(&env.config, false, 1_796_126_400.0);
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
    assert_eq!(*fake.shim_runs.borrow(), 1, "the Python steps still ran");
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
