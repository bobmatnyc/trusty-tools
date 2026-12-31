//! Rust against Python on copies of the live ledgers (skips with a printed reason without python3 or the ledgers).
//!
//! Why: the golden test replays a small synthetic ledger. The claim "same files, same
//! formats, switching back is just running the Python" also has to hold on the real
//! Architect ledger (24 task key orders, a megabyte of log) and tm-dogfood's legacy
//! one. These tests copy both to temp dirs, never touching a live ledger, run the
//! Python and the Rust on the same instant (`tests/support/frozen_py.py` and
//! `TRUSTY_IL_NOW`), and compare bytes.
//! What: digest byte equality at four budgets; the same IL blocks applied by both
//! (state, log, archive, stdout, exit code); a verb sweep; Python-writes-Rust-reads and
//! the reverse; mixed Python and Rust writers on one lock.
//! Run: `cargo test -p trusty-architect --test il_parity -- --nocapture` (#12298 AC2:
//! not ignored; each test passes with a `SKIP:` line when none of its variables is set,
//! and fails naming what is missing when some are set and the rig is incomplete).
//! Config (no defaults): `ARCHITECT_SCRIPTS`, `ARCHITECT_IL_LIVE` (the Architect's
//! `.trusty-mpm/datg`), `DOGFOOD_DATG`. The
//! live ledgers are only read: [`Side::new`] copies each into a temp dir first.
//! Gate (#12294): with `ARCHITECT_PARITY_GATE` set, a missing python3 or script fails, and
//! the ledgers are the made-up `tests/fixtures/il/base_datg` and `legacy_datg` (options as
//! `{"l": label}` with `"rec": true` only on a recommended one, mixed key orders, a done
//! task with no dates), never `ARCHITECT_IL_LIVE` or `DOGFOOD_DATG`, so no record of a real ledger can reach a gate log.
//! Test: `digest_is_byte_equal_to_python`, `apply_blocks_write_the_same_ledger_as_python`,
//! `verb_sweep_writes_the_same_ledger_as_python`, `python_and_rust_read_each_others_writes`,
//! `mixed_python_and_rust_writers_serialise`, `clean_drops_only_the_unported_dashboard_notes`,
//! `the_gate_names_an_unset_scripts_dir`.

mod il_support;
mod python_gate;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use il_support::*;
use python_gate::{Tally, assert_gate_names, expect_exit, gate_on, skip};
use trusty_architect::il::{Json, Out};

fn scripts() -> PathBuf {
    PathBuf::from(std::env::var("ARCHITECT_SCRIPTS").unwrap_or_default())
}

fn ledgers() -> Vec<(&'static str, PathBuf)> {
    let arch = std::env::var("ARCHITECT_IL_LIVE").unwrap_or_default();
    let dog = std::env::var("DOGFOOD_DATG").unwrap_or_default();
    vec![("architect", arch.into()), ("dogfood", dog.into())]
}

/// The two made-up ledgers of a gate run; the second is what the mixed-writer test races on.
fn made_up_ledgers() -> Vec<(&'static str, PathBuf)> {
    vec![
        ("base", fixture("base_datg")),
        ("legacy", fixture("legacy_datg")),
    ]
}

/// Why: #12298 AC2 has these tests run, not ignored; a host without the rig
/// passes with a printed reason, but a rig that is named and broken must fail.
/// What: `None` with a `SKIP:` line naming `test` when all three variables are unset or
/// empty; a panic naming what is missing when any is set and python3,
/// `datg.py` or a ledger's `state.json` is absent; else the ledgers. In a gate
/// run (#12294) nothing skips, `ARCHITECT_SCRIPTS` alone is needed, and the
/// ledgers are [`made_up_ledgers`].
/// Test: `the_gate_names_an_unset_scripts_dir`.
fn rig(test: &str) -> Option<Vec<(&'static str, PathBuf)>> {
    const VARS: [&str; 3] = ["ARCHITECT_SCRIPTS", "ARCHITECT_IL_LIVE", "DOGFOOD_DATG"];
    let set = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty());
    let gate = gate_on();
    if !gate && !VARS.iter().any(|k| set(k)) {
        skip(test, &format!("{} is unset", VARS.join(" is unset, ")));
        return None;
    }
    let needed = if gate { 1 } else { VARS.len() };
    let files: &[&str] = if gate {
        &["datg.py", "ilio.py", "il_remind.py"]
    } else {
        &["datg.py"]
    };
    let found = if gate { made_up_ledgers() } else { ledgers() };
    let mut missing: Vec<String> = VARS
        .iter()
        .take(needed)
        .filter(|k| !set(k))
        .map(|k| format!("{k} is unset"))
        .collect();
    let python = Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !python {
        missing.push("python3 does not run".to_owned());
    }
    for f in files {
        if set("ARCHITECT_SCRIPTS") && !scripts().join(f).is_file() {
            missing.push(format!("{} has no {f}", scripts().display()));
        }
    }
    for (name, p) in &found {
        if !p.as_os_str().is_empty() && !p.join("state.json").is_file() {
            missing.push(format!(
                "the {name} ledger {} has no state.json",
                p.display()
            ));
        }
    }
    assert!(
        missing.is_empty(),
        "il_parity rig is named but broken: {}",
        missing.join("; ")
    );
    Some(found)
}

/// #12294: a gate run without the scripts dir fails and names the variable; a plain run skips.
#[test]
fn the_gate_names_an_unset_scripts_dir() {
    assert_gate_names(
        "digest_is_byte_equal_to_python",
        &["ARCHITECT_SCRIPTS", "ARCHITECT_IL_LIVE", "DOGFOOD_DATG"],
        &[],
        "ARCHITECT_SCRIPTS is unset",
    );
}

fn frozen_py() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/frozen_py.py")
}

struct Side {
    project: PathBuf,
    ilio: PathBuf,
    work: PathBuf,
}

impl Side {
    fn new(root: &Path, name: &str, src: &Path) -> Side {
        let work = root.join(name);
        let project = project_with(&work, src);
        let ilio = work.join("ilio");
        fs::create_dir_all(&ilio).unwrap();
        fs::create_dir_all(work.join("dash")).unwrap();
        Side {
            project,
            ilio,
            work,
        }
    }

    fn dir(&self) -> PathBuf {
        datg_dir(&self.project)
    }

    fn env(&self) -> Vec<(String, String)> {
        let w = self.work.to_str().unwrap();
        vec![
            ("DATG_NOTIFY_CMD".into(), "/usr/bin/true".into()),
            ("ILIO_PROJECT".into(), self.project.to_str().unwrap().into()),
            ("ILIO_DIR".into(), self.ilio.to_str().unwrap().into()),
            ("ILIO_WHO".into(), "tm-architect".into()),
            ("DASHBOARD_ROOT".into(), format!("{w}/dash")),
            ("ARCHITECT_INBOX_DIR".into(), format!("{w}/inbox")),
        ]
    }

    fn py(&self, prog: &str, args: &[&str], stdin: &str, epoch: i64) -> Out {
        let mut cmd = Command::new("python3");
        cmd.args(["-I"]).arg(frozen_py()).arg(scripts()).arg(prog);
        if prog == "datg" {
            cmd.args(["--project"]).arg(&self.project);
        }
        cmd.args(args).env("FROZEN_EPOCH", epoch.to_string());
        for (k, v) in self.env() {
            cmd.env(k, v);
        }
        for k in ["DATG_SESSION", "DATG_STATE_DIR", "TMUX_PANE"] {
            cmd.env_remove(k);
        }
        exec(cmd, stdin)
    }

    fn rs(&self, prog: &str, args: &[&str], stdin: &str, epoch: i64) -> Out {
        let mut full: Vec<&str> = vec![prog];
        let proj = self.project.to_str().unwrap().to_owned();
        if prog == "datg" {
            full.extend(["--project", &proj]);
        }
        full.extend(args);
        let env = self.env();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        run_bin(&full, stdin, &env, Some(epoch))
    }
}

fn exec(mut cmd: Command, stdin: &str) -> Out {
    use std::io::Write;
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    let o = child.wait_with_output().unwrap();
    Out {
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        code: o.status.code().unwrap_or(-1),
    }
}

/// Why: Python's `close` of an ar-T task prints a dashboard note on stderr
/// (`il_dashboard_sync.py`, DB path hard-coded), which the Rust port never emits.
/// What: drops the lines the two sides legitimately differ on, and nothing else.
/// Test: `clean_drops_only_the_unported_dashboard_notes`.
// See #12298 (comment 7579621623): dashboard-close not ported
// https://github.com/bobmatnyc/trusty-tools/issues/12298#issuecomment-7579621623
fn clean(s: &str) -> String {
    s.lines()
        .filter(|l| {
            !l.starts_with("task_steer:")
                && !l.starts_with("ilio: steering")
                && !l.starts_with("trusty-architect-il: warning: TRUSTY_IL_NOW")
                && !l.starts_with("datg: dashboard:")
                && !l.starts_with("datg: warning: dashboard:")
        })
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The first line two texts differ on, for a readable failure.
fn first_diff(a: &str, b: &str) -> String {
    let (la, lb): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let n = (0..la.len().max(lb.len()))
        .find(|&i| la.get(i) != lb.get(i))
        .unwrap_or(0);
    format!("line {n}:\n py: {:?}\n rs: {:?}", la.get(n), lb.get(n))
}

/// The two sides live in `<name>-py` and `<name>-rs` (same length); a path in the output differs by that only.
fn side_neutral(s: &str) -> String {
    s.replace("-py/", "-@@/").replace("-rs/", "-@@/")
}

#[test]
fn clean_drops_only_the_unported_dashboard_notes() {
    let py = "datg: dashboard: no open dashboard task links for ar-A00; dashboard unchanged\n\
              datg: note: kept\n\
              datg: warning: dashboard: ar-A00 not closed on the dashboard (boom)\n";
    assert_eq!(clean(py), "datg: note: kept\n");
}

/// [`expect_exit`] of a Python run.
fn py_exits(label: &str, py: &Out, want: &[i32]) {
    // `exec` gives -1 for a Python ended by a signal; no test expects it.
    expect_exit(label, Some(py.code), &py.stderr, want);
}

/// The exit codes of a bare `fresh`: a live ledger may be stale (1), a made-up one is not.
fn fresh_exits() -> &'static [i32] {
    if gate_on() { &[0] } else { &[0, 1] }
}

/// Python ended with a code in `want`, and Rust gives the same stdout, stderr and code.
fn same_run(label: &str, want: &[i32], py: &Out, rs: &Out) {
    py_exits(label, py, want);
    let (a, b) = (side_neutral(&py.stdout), side_neutral(&rs.stdout));
    assert!(a == b, "{label}: stdout differs at {}", first_diff(&a, &b));
    assert_eq!(
        clean(&side_neutral(&py.stderr)),
        clean(&side_neutral(&rs.stderr)),
        "{label}: stderr"
    );
    assert_eq!(py.code, rs.code, "{label}: exit code");
}

fn same_files(label: &str, a: &Side, b: &Side) {
    assert_eq!(names(&a.dir()), names(&b.dir()), "{label}: file set");
    for n in names(&a.dir()) {
        assert_eq!(read(&a.dir(), &n), read(&b.dir(), &n), "{label}: {n}");
    }
}

fn state(s: &Side) -> Json {
    Json::parse(&read(&s.dir(), "state.json")).unwrap()
}

fn written_epoch(s: &Side) -> i64 {
    state(s)
        .get("session")
        .and_then(|x| x.i("written_epoch"))
        .unwrap()
}

#[test]
fn digest_is_byte_equal_to_python() {
    let Some(ledgers) = rig("il_parity::digest_is_byte_equal_to_python") else {
        return;
    };
    let mut tally = Tally::new("il_parity::digest_is_byte_equal_to_python", &["datg.py"]);
    let tmp = tempfile::tempdir().unwrap();
    for (name, src) in ledgers {
        let side = Side::new(tmp.path(), name, &src);
        let epoch = written_epoch(&side) + 90;
        for n in ["3000", "800", "200", "120"] {
            let args = ["digest", "--no-log", "--max-tokens", n];
            same_run(
                &format!("{name} digest {n}"),
                &[0],
                &side.py("datg", &args, "", epoch),
                &side.rs("datg", &args, "", epoch),
            );
            tally.add("datg.py", 1);
        }
        // An hour later every task is past its progress age: the STALE flags flip the same way.
        let args = ["digest", "--no-log", "--max-tokens", "3000"];
        same_run(
            &format!("{name} digest +2d"),
            &[0],
            &side.py("datg", &args, "", epoch + 2 * 86_400),
            &side.rs("datg", &args, "", epoch + 2 * 86_400),
        );
        tally.add("datg.py", 1);
        // The write is 90 s old, so `--max-age 1` (minutes) is stale.
        let reads: [(Vec<&str>, &[i32]); 6] = [
            (vec!["fresh"], fresh_exits()),
            (vec!["fresh", "--max-age", "1"], &[1]),
            (vec!["show", "--brief"], &[0]),
            (vec!["show"], &[0]),
            (vec!["acts", "--limit", "5"], &[0]),
            (vec!["reminders", "--all"], &[0]),
        ];
        for (args, want) in reads {
            same_run(
                &format!("{name} {args:?}"),
                want,
                &side.py("datg", &args, "", epoch),
                &side.rs("datg", &args, "", epoch),
            );
            tally.add("datg.py", 1);
        }
    }
    tally.finish();
}

/// An id of a live task with no reminders and one with a pct, for the blocks.
fn pick(s: &Side) -> (String, Option<i64>, Option<String>) {
    let st = state(s);
    let live = |t: &&Json| matches!(t.s("status"), "open" | "running");
    let any = st.arr("tasks").iter().find(live).expect("a live task");
    let closable = st.arr("tasks").iter().filter(live).find(|t| {
        t.arr("reminders").iter().all(|r| r.s("state") == "done") && t.s("id") != any.s("id")
    });
    (
        any.s("id").to_owned(),
        any.i("pct"),
        closable.map(|t| t.s("id").to_owned()),
    )
}

#[test]
fn apply_blocks_write_the_same_ledger_as_python() {
    let Some(ledgers) = rig("il_parity::apply_blocks_write_the_same_ledger_as_python") else {
        return;
    };
    let mut tally = Tally::new(
        "il_parity::apply_blocks_write_the_same_ledger_as_python",
        &["ilio.py"],
    );
    let tmp = tempfile::tempdir().unwrap();
    for (name, src) in ledgers {
        let (py, rs) = (
            Side::new(tmp.path(), &format!("{name}-py"), &src),
            Side::new(tmp.path(), &format!("{name}-rs"), &src),
        );
        let epoch = written_epoch(&py) + 600;
        let (tid, pct, closable) = pick(&py);
        let cur = pct.unwrap_or(0);
        let (p1, p2, p3) = ((cur + 7) % 99 + 1, (cur + 13) % 99 + 1, (cur + 21) % 99 + 1);
        // Each block and the exit code of its `apply`.
        let mut blocks: Vec<(String, i32)> = vec![
            (
                format!(
                    "```il\ntask: {tid}\ndone: moved along\npct: {p1}\nremaining: 1h\nnext: continue the work\ndelta: smoke\ndecided: go\n```\n"
                ),
                0,
            ),
            (
                format!(
                    "```il\ntask: {tid}\ndone: reviewed\npct: {p2}\nnext: n\nact: reviewed it | owner: go ahead | ev: PR #9 | refs: PR #9\nevidence: e\n```\n"
                ),
                0,
            ),
            (
                format!(
                    "```il\ntask: {tid}\ndone: x\npct: {p3}\nremind: {tid} at=2027-01-01 every=7d \"ping the owner\"\nnext: n\n```\n"
                ),
                0,
            ),
            (
                format!("```il\ntask: {tid}\ndone: x\npct: {p3}\nnext: n\n```\n"),
                0,
            ),
            (
                format!(
                    "```il\ntask: {tid}\ndone: x\npct: {}\nnew: T \"Parity probe task\" done_when=\"probe passes\"\nnew: T \"Parity probe task two\" done_when=\"probe passes\"\nnext: n\n```\n",
                    p3 % 99 + 1
                ),
                0,
            ),
            ("no block at all".to_owned(), 1),
        ];
        if let Some(c) = closable {
            blocks.push((format!("```il\ntask: {tid}\ndone: finished\npct: 100\nclose: {c}\nnext: n\nevidence: verified by hand\n```\n"), 0));
        }
        for (n, (block, want)) in blocks.iter().enumerate() {
            let at = epoch + 60 * n as i64;
            let (a, b) = (
                py.py("ilio", &["apply"], block, at),
                rs.rs("ilio", &["apply"], block, at),
            );
            same_run(&format!("{name} block {n}"), &[*want], &a, &b);
            let mut a_files = names(&py.dir());
            a_files.retain(|f| f != ".lock");
            for f in a_files {
                assert_eq!(
                    read(&py.dir(), &f),
                    read(&rs.dir(), &f),
                    "{name} block {n}: {f}"
                );
            }
            tally.add("ilio.py", 1);
        }
        same_files(&format!("{name} after blocks"), &py, &rs);
        // Rejects change nothing and report the same text.
        for bad in [
            "```il\ntask: zz-T99\ndone: x\npct: 1\nnext: n\n```\n",
            "```il\ntask: free: x\ndone: x\nnext: n\n```\n",
        ] {
            same_run(
                &format!("{name} reject"),
                &[1],
                &py.py("ilio", &["apply"], bad, epoch + 9000),
                &rs.rs("ilio", &["apply"], bad, epoch + 9000),
            );
            tally.add("ilio.py", 1);
        }
        same_files(&format!("{name} after rejects"), &py, &rs);
    }
    tally.finish();
}

#[test]
fn verb_sweep_writes_the_same_ledger_as_python() {
    let Some(ledgers) = rig("il_parity::verb_sweep_writes_the_same_ledger_as_python") else {
        return;
    };
    let mut tally = Tally::new(
        "il_parity::verb_sweep_writes_the_same_ledger_as_python",
        &["datg.py"],
    );
    let tmp = tempfile::tempdir().unwrap();
    for (name, src) in ledgers {
        let (py, rs) = (
            Side::new(tmp.path(), &format!("{name}-py"), &src),
            Side::new(tmp.path(), &format!("{name}-rs"), &src),
        );
        let epoch = written_epoch(&py) + 600;
        let (tid, _, closable) = pick(&py);
        let goal = state(&py)
            .arr("goals")
            .iter()
            .find(|g| g.s("status") == "active")
            .unwrap()
            .s("id")
            .to_owned();
        let mut steps: Vec<(Vec<String>, String, i64)> = Vec::new();
        let mut s = |args: &[&str], stdin: &str, at: i64| {
            steps.push((
                args.iter().map(|a| (*a).to_owned()).collect(),
                stdin.to_owned(),
                at,
            ))
        };
        s(
            &[
                "add",
                "T",
                "--title",
                "Sweep probe",
                "--goal",
                &goal,
                "--done-when",
                "sweep ok",
            ],
            "",
            epoch,
        );
        s(
            &[
                "add",
                "D",
                "--title",
                "Sweep decision",
                "--goal",
                &goal,
                "--opts",
                "yes*,no",
            ],
            "",
            epoch + 10,
        );
        s(
            &["add", "A", "--title", "Sweep action", "--goal", &goal],
            "",
            epoch + 20,
        );
        s(
            &["update", &tid, "--priority", "2", "--note", "sweep"],
            "",
            epoch + 30,
        );
        s(&["update", &tid, "--to", "someone"], "", epoch + 40);
        s(
            &[
                "session",
                "set",
                "--next",
                "sweep next",
                "--wait",
                "owner:sweep",
                "--ref",
                "sweepref=local/briefs/sweep.md",
            ],
            "",
            epoch + 50,
        );
        s(
            &[
                "act",
                "--who",
                "w",
                "--what",
                "sweep act",
                "--refs",
                "PR #1",
            ],
            "",
            epoch + 60,
        );
        s(
            &[
                "remind",
                &tid,
                "--at",
                "2027-02-02",
                "--note",
                "sweep reminder",
            ],
            "",
            epoch + 70,
        );
        s(&["rebalance"], "", epoch + 80);
        s(&["reminders", "--all", "--json"], "", epoch + 90);
        s(&["acts", "--limit", "3"], "", epoch + 100);
        s(
            &["batch"],
            r#"[{"op":"act","who":"w","what":"in a batch"},{"op":"pulse","id":"@T@","note":"batched pulse","pct":"55"}]"#,
            epoch + 110,
        );
        if let Some(c) = &closable {
            s(
                &["close", c, "--outcome", "verified in the sweep"],
                "",
                epoch + 120,
            );
            s(&["archive-show", c], "", epoch + 130);
        }
        s(&["prune", "--dry-run"], "", epoch + 140);
        s(&["prune"], "", epoch + 150);
        s(&["fresh"], "", epoch + 160);
        s(&["digest", "--no-log"], "", epoch + 170);
        s(&["rotate"], "", epoch + 10 * 86_400);
        s(
            &["digest", "--no-log", "--max-tokens", "800"],
            "",
            epoch + 10 * 86_400 + 10,
        );
        for (n, (args, stdin, at)) in steps.iter().enumerate() {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let stdin = stdin.replace("@T@", &tid);
            let (a, b) = (
                py.py("datg", &args, &stdin, *at),
                rs.rs("datg", &args, &stdin, *at),
            );
            let want: &[i32] = if args == ["fresh"] {
                fresh_exits()
            } else {
                &[0]
            };
            same_run(&format!("{name} step {n} {args:?}"), want, &a, &b);
            for f in names(&py.dir()) {
                assert_eq!(
                    read(&py.dir(), &f),
                    read(&rs.dir(), &f),
                    "{name} step {n} {args:?}: {f}"
                );
            }
            tally.add("datg.py", 1);
        }
        same_files(&format!("{name} after sweep"), &py, &rs);
    }
    tally.finish();
}

#[test]
fn python_and_rust_read_each_others_writes() {
    let Some(ledgers) = rig("il_parity::python_and_rust_read_each_others_writes") else {
        return;
    };
    let mut tally = Tally::new(
        "il_parity::python_and_rust_read_each_others_writes",
        &["datg.py"],
    );
    let tmp = tempfile::tempdir().unwrap();
    for (name, src) in ledgers {
        let side = Side::new(tmp.path(), name, &src);
        let at = written_epoch(&side) + 600;
        let goal = state(&side)
            .arr("goals")
            .iter()
            .find(|g| g.s("status") == "active")
            .unwrap()
            .s("id")
            .to_owned();
        let add = [
            "add",
            "T",
            "--title",
            "Cross probe",
            "--goal",
            &goal,
            "--done-when",
            "x",
        ];
        let digest = ["digest", "--no-log", "--max-tokens", "3000"];
        // Rust writes, Python reads.
        assert_eq!(side.rs("datg", &add, "", at).code, 0);
        let (p, r) = (
            side.py("datg", &digest, "", at + 5),
            side.rs("datg", &digest, "", at + 5),
        );
        py_exits(&format!("{name} read after rust write"), &p, &[0]);
        assert!(
            p.stdout.contains("Cross probe"),
            "{name}: python reads what rust wrote"
        );
        same_run(&format!("{name} read after rust write"), &[0], &p, &r);
        tally.add("datg.py", 1);
        // Python writes, Rust reads.
        let add2 = [
            "add",
            "T",
            "--title",
            "Cross probe two",
            "--goal",
            &goal,
            "--done-when",
            "x",
        ];
        let added = side.py("datg", &add2, "", at + 60);
        py_exits(&format!("{name} python add"), &added, &[0]);
        let (p, r) = (
            side.py("datg", &digest, "", at + 65),
            side.rs("datg", &digest, "", at + 65),
        );
        py_exits(&format!("{name} read after python write"), &p, &[0]);
        assert!(
            r.stdout.contains("Cross probe two"),
            "{name}: rust reads what python wrote"
        );
        same_run(&format!("{name} read after python write"), &[0], &p, &r);
        tally.add("datg.py", 1);
    }
    tally.finish();
}

#[test]
fn mixed_python_and_rust_writers_serialise() {
    let Some(ledgers) = rig("il_parity::mixed_python_and_rust_writers_serialise") else {
        return;
    };
    let mut tally = Tally::new(
        "il_parity::mixed_python_and_rust_writers_serialise",
        &["datg.py"],
    );
    let tmp = tempfile::tempdir().unwrap();
    let (name, src) = &ledgers[1];
    let side = std::sync::Arc::new(Side::new(tmp.path(), name, src));
    let v0 = state(&side).i("v").unwrap();
    let lines0 = read(&side.dir(), "log.jsonl").lines().count();
    let mut handles = Vec::new();
    for w in 0..6 {
        let side = std::sync::Arc::clone(&side);
        handles.push(std::thread::spawn(move || {
            for n in 0..8 {
                let next = format!("mixed {w}-{n}");
                let epoch = 1_800_000_000 + i64::from(w) * 100 + n;
                let args = ["session", "set", "--next", &next];
                if w % 2 == 0 {
                    let out = side.py("datg", &args, "", epoch);
                    py_exits(&format!("writer {w}"), &out, &[0]);
                } else {
                    let out = side.rs("datg", &args, "", epoch);
                    assert_eq!(out.code, 0, "writer {w}: {}", out.stderr);
                }
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(
        state(&side).i("v"),
        Some(v0 + 48),
        "every write landed once"
    );
    let log = read(&side.dir(), "log.jsonl");
    assert_eq!(log.lines().count(), lines0 + 48);
    assert!(
        log.lines().all(|l| Json::parse(l).is_ok()),
        "no torn log line"
    );
    assert!(
        names(&side.dir()).iter().all(|n| !n.contains(".tmp.")),
        "{:?}",
        names(&side.dir())
    );
    // Python's half of the 48 writes counted above.
    tally.add("datg.py", 24);
    tally.finish();
}
