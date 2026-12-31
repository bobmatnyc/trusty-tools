//! #12294: the switch that makes "nothing was compared" a failure.
//!
//! Why: the tests that run a real Python return early and pass when it, a
//! script or a variable is missing, so a run that compared nothing was green.
//! What: with [`GATE`] set, [`skip`] panics naming the missing input and
//! [`Tally::finish`] prints each writer's compared cases and panics on a zero.
//! Without it `skip` prints one `SKIP: <test or verb>: <reason>` line and
//! `finish` does nothing. [`expect_exit`] fails on a Python exit the test does
//! not expect, in every run. Each test binary uses a subset, so unused items are
//! allowed here.
//! Where the lines show: `cargo test` shows them on a pass. `cargo nextest run`
//! captures the whole process and hides a passing test's output, in CI too,
//! unless it runs with `--success-output immediate`,
//! `NEXTEST_SUCCESS_OUTPUT=immediate` or `success-output = "immediate"` in the
//! profile.
//! Test: `tests/python_gate_rules.rs` and the `the_gate_names_*` tests of the
//! five parity binaries.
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

/// Called once per skipped case. `what` is the test, with the verb or case when only that is skipped.
///
/// Why: a case that did not run must leave a trace although its test passes.
/// What: a plain run prints `SKIP: <what>: <missing>`; a gate run panics naming `missing`.
/// Test: `the_gate_names_a_missing_python` (dashboard_two_writers.rs), through [`assert_gate_names`].
pub fn skip(what: &str, missing: &str) {
    assert!(
        !gate_on(),
        "parity gate: {what}: {missing}; nothing was compared against Python"
    );
    // The process stderr, not `eprintln!`, which libtest captures on a pass; one write per line.
    let _ = std::io::stderr().write_all(format!("SKIP: {what}: {missing}\n").as_bytes());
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

    /// The test's name, for a [`skip`] of one of its cases.
    pub fn test(&self) -> &'static str {
        self.test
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
/// Why: proves on the real test that a skip passes with a trace in a plain run and fails in a gate run.
/// What: panics unless the plain run passes and its stderr has a `SKIP:` line naming `test` and
/// `missing`, and the gate run fails with `missing` in its output. Neither run gets `--nocapture`,
/// so a line libtest captures does not count.
pub fn assert_gate_names(test: &str, unset: &[&str], set: &[(&str, &Path)], missing: &str) {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let run = |gate: bool| {
        let mut cmd = Command::new(&exe);
        cmd.args(["--exact", test])
            .env_remove(GATE)
            .env_remove("RUST_TEST_NOCAPTURE");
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
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let text = format!("{}{err}", String::from_utf8_lossy(&out.stdout));
        (out.status.success(), text, err)
    };
    let (passed, text, err) = run(false);
    assert!(
        passed && text.contains("1 passed"),
        "plain run of {test}:\n{text}"
    );
    assert!(
        err.lines()
            .any(|l| l.starts_with("SKIP: ") && l.contains(test) && l.contains(missing)),
        "plain run of {test} shows no SKIP line naming {missing:?}:\n{text}"
    );
    let (passed, text, _) = run(true);
    assert!(
        !passed,
        "gate run of {test} passed with an input missing:\n{text}"
    );
    assert!(
        text.contains(missing),
        "gate run of {test} does not name {missing:?}:\n{text}"
    );
}
