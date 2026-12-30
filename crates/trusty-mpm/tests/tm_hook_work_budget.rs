//! Both guard hooks refuse a command that takes more work than one call may
//! spend.
//!
//! Why: a guard that passes its deadline refuses nothing, so the bound has to
//! come from the work done, and only the built binary proves that each hook
//! opens the budget and turns a spent one into a refusal.
//! What: runs `tm hook --pm-guard` and `tm hook --egress-guard` on a command
//! whose writes multiply, and on an ordinary command.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_work_budget::`.

use crate::common;
use crate::tm_hook_pm_guard_trust_anchor_8878::{Fixture, bash_payload, run, run_under_claude};

use std::io::Write;
use std::process::Stdio;

/// What every refusal for a spent budget says.
const SPENT: &str = "takes more work to read than the guard spends on one call";

/// 60 values for one name, read by thousands of redirects.
fn many_values_many_writes() -> String {
    let values: String = (0..60).map(|n| format!("A=/v{n};")).collect();
    format!("{values}{}", ">$A;".repeat(12_000))
}

/// Run `tm hook --egress-guard` on `stdin`.
fn egress(fx: &Fixture, stdin: &str) -> String {
    let mut child = common::tm_command_in(&fx.home)
        .args(["--url", "http://127.0.0.1:1", "hook", "--egress-guard"])
        .current_dir(&fx.project)
        .env("CLAUDE_PROJECT_DIR", &fx.project)
        .env_remove("TRUSTY_MPM_SESSION_PROFILE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn `tm hook --egress-guard`");
    let mut pipe = child.stdin.take().expect("stdin");
    pipe.write_all(stdin.as_bytes()).expect("write stdin");
    drop(pipe);
    let out = child.wait_with_output().expect("wait");
    assert!(out.status.success(), "the guard exits 0: {out:?}");
    String::from_utf8(out.stdout).expect("utf-8 stdout")
}

/// A spent budget refuses in both hooks, the Architect's session included.
#[test]
fn a_command_past_the_work_budget_is_refused_in_every_session() {
    let fx = Fixture::new();
    let payload = bash_payload(&fx, &many_values_many_writes());
    for (who, out) in [
        ("pm", run(&fx, &payload, &[], None)),
        ("architect", run_under_claude(&fx, &payload, true)),
        ("egress", egress(&fx, &payload)),
    ] {
        assert!(out.contains(SPENT), "{who}: {out}");
        assert!(out.contains("\"permissionDecision\":\"deny\""), "{who}");
    }
}

/// The same shape at an ordinary size stays inside the budget.
#[test]
fn an_ordinary_command_stays_within_the_work_budget() {
    let fx = Fixture::new();
    let command = "for f in a b c; do cp \"$f\" /tmp/out/; done; D=/tmp/o; echo x > \"$D/y\"";
    let payload = bash_payload(&fx, command);
    assert_eq!(run(&fx, &payload, &[], None), "");
    assert_eq!(egress(&fx, &payload), "");
}
