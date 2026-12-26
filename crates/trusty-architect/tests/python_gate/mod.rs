//! #12294: the switch that makes "nothing was compared" a failure.
//!
//! Why: the tests that run a real Python return early and pass when it, a
//! script or a variable is missing, so a run that compared nothing was green.
//! What: with [`GATE`] set, [`skip`] panics naming the missing input and
//! [`Tally::finish`] prints each writer's compared cases and panics on a zero.
//! Without it both do nothing. [`expect_exit`] fails on a Python exit the test
//! does not expect, in every run. Each test binary uses a subset, so unused items
//! are allowed here.
//! Test: `tests/python_gate_rules.rs` and the `the_gate_names_*` tests of the
//! four parity binaries.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::process::Command;

/// Set to any non-empty value, this turns every skip into a failure.
pub const GATE: &str = "ARCHITECT_PARITY_GATE";

/// Whether this is a gate run.
pub fn gate_on() -> bool {
    std::env::var_os(GATE).is_some_and(|v| !v.is_empty())
}

/// Called on every skip path: returns in a plain run, panics naming `missing` in a gate run.
/// Test: `the_gate_names_a_missing_python` (dashboard_two_writers.rs).
pub fn skip(missing: &str) {
    assert!(
        !gate_on(),
        "parity gate: {missing}; nothing was compared against Python"
    );
}

/// Fails unless Python ended as the test expects; call it before comparing any output.
///
/// Why: a Python that crashed prints no stdout, and the comparison then shows only `py: None`.
/// What: panics with the exit code (`None`: ended by a signal) and stderr when `code` is not in
/// `want`, and on a traceback or an argparse usage error, whose codes 1 and 2 a refusal also uses.
/// Test: `an_unexpected_python_exit_shows_its_code_and_stderr`,
/// `a_python_crash_is_never_an_expected_refusal`, `an_expected_refusal_passes`.
pub fn expect_exit(label: &str, code: Option<i32>, stderr: &str, want: &[i32]) {
    let crashed =
        stderr.contains("Traceback (most recent call last)") || stderr.starts_with("usage: ");
    assert!(
        !crashed && code.is_some_and(|c| want.contains(&c)),
        "{label}: python ended with exit code {code:?}, expected one of {want:?}; its stderr:\n{stderr}"
    );
}

/// The cases one test compared, per Python writer.
#[must_use = "call finish() at the end of the test"]
pub struct Tally {
    test: &'static str,
    compared: BTreeMap<&'static str, usize>,
}

impl Tally {
    /// A count of zero for each of `writers`.
    pub fn new(test: &'static str, writers: &[&'static str]) -> Self {
        Self {
            test,
            compared: writers.iter().map(|w| (*w, 0)).collect(),
        }
    }

    /// Records `cases` comparisons that passed against `writer`.
    pub fn add(&mut self, writer: &'static str, cases: usize) {
        *self.compared.entry(writer).or_default() += cases;
    }

    /// In a gate run, [`Tally::require_every_writer`]; nothing in a plain run.
    pub fn finish(self) {
        if gate_on() {
            self.require_every_writer();
        }
    }

    /// Prints one line per writer and panics naming each writer with no compared case.
    /// Test: `a_writer_with_no_compared_case_fails`.
    pub fn require_every_writer(self) {
        let mut empty = Vec::new();
        for (writer, cases) in &self.compared {
            // The process stderr, not `eprintln!`, which libtest captures on a pass.
            let _ = writeln!(
                std::io::stderr(),
                "PARITY GATE {} {writer}: {cases} cases compared",
                self.test
            );
            if *cases == 0 {
                empty.push(*writer);
            }
        }
        assert!(
            empty.is_empty(),
            "parity gate: {}: 0 cases compared for {}",
            self.test,
            empty.join(", ")
        );
    }
}

/// Runs `test` of this binary with `unset` removed and `set` set, once plain and once as a gate run.
///
/// Why: proves on the real test that a skip still passes in a plain run and fails in a gate run.
/// What: panics unless the plain run passes, and the gate run fails with `missing` in its output.
pub fn assert_gate_names(test: &str, unset: &[&str], set: &[(&str, &Path)], missing: &str) {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let run = |gate: bool| {
        let mut cmd = Command::new(&exe);
        cmd.args(["--exact", test, "--nocapture"]).env_remove(GATE);
        for k in unset {
            cmd.env_remove(k);
        }
        for (k, v) in set {
            cmd.env(k, v);
        }
        if gate {
            cmd.env(GATE, "1");
        }
        let out = cmd.output().expect("the test binary runs");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        (out.status.success(), text)
    };
    let (passed, text) = run(false);
    assert!(
        passed && text.contains("1 passed"),
        "plain run of {test}:\n{text}"
    );
    let (passed, text) = run(true);
    assert!(
        !passed,
        "gate run of {test} passed with an input missing:\n{text}"
    );
    assert!(
        text.contains(missing),
        "gate run of {test} does not name {missing:?}:\n{text}"
    );
}
