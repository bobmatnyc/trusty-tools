//! #12294: the Python and Rust ledger writers exclude each other, in both directions.
//!
//! Why: both write one ledger while a cutover is open. A writer that does not
//! wait for the other's lock loses the other's change without an error.
//! What: one side holds `.lock` inside a real write, the other starts a write,
//! and the test reads an order of events, not a sleep. The Python runs under
//! `tests/support/lock_probe.py`, which records "python blocked" when the kernel
//! refuses it the lock. The Rust holder stops inside its write on a [`GateClock`],
//! which it first reads under the lock. A waiting Rust writer records nothing, so
//! there a second Rust run of the same verb with a short limit must be refused by
//! the same lock while the first is unfinished, and the log must show Python's
//! write first. `il-archive` has no short limit: beside it a `datg add` is
//! refused, and its own refusal is in `a_lock_never_released_lets_no_side_write`.
//! The archive step is `datg.py prune`, `datg.py park-archive` and
//! `il-archive.py pm-ledger prune`.
//! Scripts: `$ARCHITECT_SCRIPTS`, else the bundled ones, which have no
//! `park-archive`. With `ARCHITECT_PARITY_GATE` set, a missing python3, script or
//! verb fails the test; without it each skipped case prints a `SKIP:` line
//! (`tests/python_gate`). Every ledger is a copy of the made-up `base_datg`.
//! Not covered, though each takes the same kind of ledger lock: `meta_il`, and
//! datg `init`, `rotate`, `park-restore`, the stop-hook stamp and the `ilio`
//! writes. Not covered either: `il-archive dashboard prune`, whose lock is the
//! dashboard store's, not the ledger's.
//! Test: this file.

mod il_support;
mod python_gate;

use std::cell::Cell;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use il_support::{datg_dir, fixture, names, project_with, read, read_jsonl, run_at};
use python_gate::{Tally, assert_gate_names, skip};
use serde_json::Value;
use trusty_architect::il::store::{LOCK_WAIT, lock};
use trusty_architect::il::{Ctx, Env, Json, Ledger, Paths};
use trusty_architect::{Clock, FakeClock, ilarchive};

/// The longest any one step may take; past it the test fails.
const BOUND: Duration = Duration::from_secs(60);
/// The held Rust write's time: just after `base_datg`'s last write.
const HELD_AT: f64 = 1_795_000_900.0;
/// The patient Rust writer's limit, in milliseconds.
const PATIENT_MS: &str = "60000";

const PY_ADD: [&str; 8] = [
    "add",
    "D",
    "--title",
    "Python choice",
    "--goal",
    "fx-G01",
    "--opts",
    "yes*,no",
];
const RUST_ADD: [&str; 8] = [
    "add",
    "D",
    "--title",
    "Rust choice",
    "--goal",
    "fx-G01",
    "--opts",
    "yes*,no",
];
const RUST_ADD_OP: &str = r#"[{"op":"add","kind":"D","title":"Rust choice","goal":"fx-G01","opts":[{"l":"yes","rec":true},{"l":"no"}]}]"#;
const RUST_CLOSE_OP: &str =
    r#"[{"op":"close","id":"fx-T04","outcome":"verified in the test, PR #1"}]"#;
const PY_CLOSE: [&str; 4] = [
    "close",
    "fx-T04",
    "--outcome",
    "verified in the test, PR #1",
];

/// One archive verb: the [`Tally`] row, its log id, the task it moves, and the file prefix the task moves to.
struct Step {
    writer: &'static str,
    log_id: &'static str,
    moves: &'static str,
    into: &'static str,
}

const PRUNE: Step = Step {
    writer: "datg.py prune",
    log_id: "fx-prune",
    moves: "fx-T05",
    into: "archive.jsonl",
};
const PARK: Step = Step {
    writer: "datg.py park-archive",
    log_id: "fx-park",
    moves: "fx-T06",
    into: "parked.json",
};
/// Moves the task the other side closed while this step waited.
const PM_LEDGER: Step = Step {
    writer: "il-archive.py pm-ledger prune",
    log_id: "fx-archive",
    moves: "fx-T04",
    into: "archive-",
};
const STEPS: [&Step; 3] = [&PRUNE, &PARK, &PM_LEDGER];

/// The scripts directory, or `None` with a [`skip`] of `test` when python3 or a script is missing.
fn scripts(test: &str) -> Option<PathBuf> {
    let dir = std::env::var_os("ARCHITECT_SCRIPTS")
        .filter(|v| !v.is_empty())
        .map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../python/trusty-architect/scripts"),
            PathBuf::from,
        );
    let runs = Command::new("python3")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !runs {
        skip(test, "python3 does not run");
        return None;
    }
    for f in ["datg.py", "il-archive.py"] {
        if !dir.join(f).is_file() {
            skip(test, &format!("{} has no {f}", dir.display()));
            return None;
        }
    }
    Some(dir)
}

/// Whether `datg.py` has `park-archive`; a [`skip`] of that verb in `test` when it does not.
fn has_park(test: &str, scripts: &Path) -> bool {
    let found = read(scripts, "datg.py").contains("park-archive");
    if !found {
        skip(
            &format!("{test} ({})", PARK.writer),
            "this datg.py has no park-archive (set ARCHITECT_SCRIPTS)",
        );
    }
    found
}

/// A made-up ledger with a done task (`fx-T05`), a parked one (`fx-T06`) and an archived one (`fx-T03`).
struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
}

impl World {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("canonical root");
        let project = project_with(&root, &fixture("base_datg"));
        let state = datg_dir(&project).join("state.json");
        let mut st: Value =
            serde_json::from_str(&fs::read_to_string(&state).expect("state")).expect("json");
        for t in st["tasks"].as_array_mut().expect("tasks") {
            if t["id"] == "fx-T05" {
                t["status"] = "done".into();
                t["outcome"] = "verified in the test".into();
            } else if t["id"] == "fx-T06" {
                t["status"] = "parked".into();
            }
        }
        fs::write(&state, format!("{st}\n")).expect("state");
        fs::create_dir(root.join("projects")).expect("projects");
        fs::write(
            root.join("projects/p.md"),
            "- trusty-memory palace: made-up\n",
        )
        .expect("palace line");
        fs::write(
            root.join("mem.sh"),
            format!(
                "printf '%s\\n' \"$2\" >> '{}'\n",
                root.join("mem.log").display()
            ),
        )
        .expect("memory stand-in");
        Self {
            _tmp: tmp,
            root,
            project,
        }
    }

    fn dir(&self) -> PathBuf {
        datg_dir(&self.project)
    }

    fn path(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }

    /// The variables both archive steps read.
    fn vars(&self) -> Vec<(String, String)> {
        vec![
            (
                "IL_ARCHIVE_MEMORY_CMD".into(),
                format!("/bin/sh {}", self.path("mem.sh")),
            ),
            ("DASHBOARD_ROOT".into(), self.path("dash")),
        ]
    }

    /// The script and arguments of an archive step, for either side.
    fn step_args(&self, step: &Step) -> (&'static str, Vec<String>) {
        let datg = |verb: &str| vec!["--project".into(), self.path("p"), verb.to_owned()];
        match step.log_id {
            "fx-prune" => ("datg.py", datg("prune")),
            "fx-park" => ("datg.py", datg("park-archive")),
            _ => (
                "il-archive.py",
                vec![
                    "--projects-dir".into(),
                    self.path("projects"),
                    "pm-ledger".into(),
                    "prune".into(),
                    "--project".into(),
                    self.path("p"),
                    "--days".into(),
                    "0".into(),
                ],
            ),
        }
    }

    /// `datg.py --project <p> <verb...>`.
    fn datg_args(&self, verb: &[&str]) -> Vec<String> {
        let mut a = vec!["--project".to_owned(), self.path("p")];
        a.extend(verb.iter().map(|s| (*s).to_owned()));
        a
    }

    /// Starts `script` under the probe; `hold` keeps its lock until [`World::go`].
    fn python(&self, scripts: &Path, script: &str, args: &[String], hold: bool) -> Python {
        let probe = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/support/lock_probe.py");
        let mut cmd = Command::new("python3");
        cmd.args(["-I", "-B"])
            .arg(probe)
            .arg(scripts)
            .arg(script)
            .args(args)
            .envs(self.vars())
            .env("HOME", &self.root)
            .env("DATG_NOTIFY_CMD", "/usr/bin/true")
            .env("ARCHITECT_INBOX_DIR", self.path("inbox"))
            .env("LOCK_PROBE_EVENTS", self.path("events"))
            .env_remove("LOCK_PROBE_GO")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for k in ["DATG_SESSION", "DATG_STATE_DIR", "TMUX_PANE"] {
            cmd.env_remove(k);
        }
        if hold {
            cmd.env("LOCK_PROBE_GO", self.path("go"));
        }
        Python(Some(cmd.spawn().expect("python3 starts")))
    }

    /// Lets a holding Python go on.
    fn go(&self) {
        fs::write(self.root.join("go"), "").expect("go file");
    }

    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("events"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn record(&self, event: &str) {
        fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.root.join("events"))
            .and_then(|mut f| f.write_all(format!("{event}\n").as_bytes()))
            .expect("event");
    }

    /// Waits until the probe records `event`; fails when `py` ends first or at [`BOUND`].
    fn wait_event(&self, py: &mut Python, event: &str) {
        let start = Instant::now();
        while !self.events().iter().any(|e| e == event) {
            if !py.running() {
                let out = py.finish();
                panic!(
                    "python ended before {event:?}: {out:?}; events {:?}",
                    self.events()
                );
            }
            assert!(start.elapsed() < BOUND, "no {event:?} within {BOUND:?}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Every ledger file but `.lock`, with its bytes.
    fn bytes(&self) -> Vec<(String, Vec<u8>)> {
        names(&self.dir())
            .into_iter()
            .map(|n| (n.clone(), fs::read(self.dir().join(&n)).expect("file")))
            .collect()
    }

    /// The task and item ids of each ledger file, one entry per copy, as `(id, file)`.
    fn places(&self) -> Vec<(String, String)> {
        let dir = self.dir();
        let mut out = Vec::new();
        for file in names(&dir) {
            let rows: Vec<Value> = if file == "state.json" || file == "parked.json" {
                let doc: Value = serde_json::from_str(&read(&dir, &file)).expect("json");
                ["tasks", "items"]
                    .iter()
                    .filter_map(|k| doc[*k].as_array().cloned())
                    .flatten()
                    .collect()
            } else if file.starts_with("archive") {
                read_jsonl(&dir.join(&file))
                    .into_iter()
                    .map(|r| r["item"].clone())
                    .collect()
            } else {
                continue;
            };
            for r in rows {
                out.push((r["id"].as_str().expect("id").to_owned(), file.clone()));
            }
        }
        out.sort();
        out
    }

    fn ids(&self) -> Vec<String> {
        self.places().into_iter().map(|(id, _)| id).collect()
    }

    fn version(&self) -> i64 {
        let st: Value = serde_json::from_str(&read(&self.dir(), "state.json")).expect("json");
        st["v"].as_i64().expect("v")
    }

    /// The ids of the log lines after the first `skip`.
    fn logged(&self, skip: usize) -> Vec<String> {
        read_jsonl(&self.dir().join("log.jsonl"))
            .iter()
            .skip(skip)
            .map(|r| r["id"].as_str().unwrap_or_default().to_owned())
            .collect()
    }

    /// Both adds landed in one state, `first`'s before `second`'s.
    fn assert_both_adds(&self, v0: i64, log0: usize, first: &str, second: &str) {
        let st: Value = serde_json::from_str(&read(&self.dir(), "state.json")).expect("json");
        let new: Vec<(&str, &str)> = st["items"]
            .as_array()
            .expect("items")
            .iter()
            .filter_map(|i| Some((i["id"].as_str()?, i["title"].as_str()?)))
            .filter(|(_, t)| t.ends_with(" choice"))
            .collect();
        let titles: Vec<&str> = new.iter().map(|(_, t)| *t).collect();
        assert_eq!(titles, [first, second]);
        assert_ne!(new[0].0, new[1].0, "one id was given twice");
        assert_eq!(self.version(), v0 + 2, "each write counted once");
        assert_eq!(self.logged(log0), [new[0].0, new[1].0], "log order");
    }

    /// The other side's close and then `step` landed; every task and item is in exactly one place.
    fn assert_archived(&self, step: &Step, ids0: &[String], log0: usize) {
        assert_eq!(self.ids(), ids0, "{}: lost or duplicated", step.writer);
        let places = self.places();
        assert!(
            places
                .iter()
                .any(|(id, f)| id == step.moves && f.starts_with(step.into)),
            "{}: {} did not move to {}: {places:?}",
            step.writer,
            step.moves,
            step.into
        );
        assert!(
            places
                .iter()
                .any(|(id, f)| id == "fx-T04" && f.starts_with("archive")),
            "{}: the close was lost: {places:?}",
            step.writer
        );
        assert_eq!(
            self.logged(log0),
            ["fx-T04", step.log_id],
            "{}: log order",
            step.writer
        );
    }

    /// `trusty-architect-il datg <args>` in process, waiting `wait_ms` (`None`: the default) for the lock.
    fn rust_datg(&self, args: &[String], wait_ms: Option<&str>) -> (i32, String) {
        let mut env = Env::bare(&self.root);
        if let Some(ms) = wait_ms {
            env = env.with("TRUSTY_IL_LOCK_WAIT_MS", ms);
        }
        let mut full = vec!["datg"];
        full.extend(args.iter().map(String::as_str));
        let out = run_at(&full, "", &env, tomorrow());
        (out.code, out.stderr)
    }

    /// The Rust `il-archive <args>` in process (its lock wait is always the default).
    fn rust_il_archive(&self, args: &[String]) -> (i32, String) {
        let vars = self.vars();
        let lookup = |k: &str| vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        let out = ilarchive::cli::run(
            args,
            &ilarchive::cli::Deps {
                clock: Arc::new(FakeClock::new(tomorrow() as f64)),
                env: &lookup,
                environ: &vars,
                checkout: None,
                cwd: &self.root,
            },
        );
        (out.code, out.stderr)
    }

    fn rust_step(&self, step: &Step) -> (i32, String) {
        let (script, args) = self.step_args(step);
        if script == "datg.py" {
            self.rust_datg(&args, Some(PATIENT_MS))
        } else {
            self.rust_il_archive(&args)
        }
    }
}

/// A day after now: later than any stamp a Python writer makes in the test.
fn tomorrow() -> i64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970");
    i64::try_from(now.as_secs()).expect("fits") + 86_400
}

/// A Python child, killed when dropped so a failed test leaves none behind.
struct Python(Option<Child>);

impl Python {
    fn running(&mut self) -> bool {
        let child = self.0.as_mut().expect("not finished");
        child.try_wait().expect("try_wait").is_none()
    }

    /// The exit code and stderr, within [`BOUND`].
    fn finish(&mut self) -> (i32, String) {
        let start = Instant::now();
        while self.running() {
            assert!(start.elapsed() < BOUND, "python still runs after {BOUND:?}");
            thread::sleep(Duration::from_millis(5));
        }
        let child = self.0.take().expect("not finished");
        let out = child.wait_with_output().expect("output");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for Python {
    fn drop(&mut self) {
        if let Some(mut c) = self.0.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// A clock whose first reading reports that the writer is inside its locked section and waits to be let go.
struct GateClock {
    first: Cell<bool>,
    held: Sender<()>,
    go: Receiver<()>,
}

impl Clock for GateClock {
    fn now_unix(&self) -> f64 {
        if self.first.replace(false) {
            self.held.send(()).expect("the test listens");
            self.go
                .recv_timeout(BOUND * 2)
                .expect("the test lets the writer go");
        }
        HELD_AT
    }

    fn sleep(&self, _: Duration) {}
}

/// A Rust write of `ops` holds the lock while `script` starts, blocks, and is let in after the release.
fn python_waits_for_rust(w: &World, scripts: &Path, script: &str, args: &[String], ops: &str) {
    thread::scope(|s| {
        let (held_tx, held_rx) = channel();
        let (go_tx, go_rx) = channel();
        let rust = s.spawn(move || {
            let clock = GateClock {
                first: Cell::new(true),
                held: held_tx,
                go: go_rx,
            };
            let mut ctx = Ctx {
                clock: &clock,
                env_session: String::new(),
                warnings: Vec::new(),
            };
            let ops = Json::parse(ops).expect("ops");
            Ledger::new(Paths::at(w.dir()))
                .write_ops(&mut ctx, ops.as_arr().expect("a list"))
                .map(|_| ())
                .map_err(|e| e.to_string())
        });
        held_rx
            .recv_timeout(BOUND)
            .expect("the Rust writer is inside its write");
        let before = w.bytes();
        let mut py = w.python(scripts, script, args, false);
        w.wait_event(&mut py, "python blocked");
        assert!(py.running(), "{script} ended under a held lock");
        assert_eq!(w.bytes(), before, "{script} wrote under a held lock");
        w.record("rust release");
        go_tx.send(()).expect("the Rust writer waits");
        rust.join()
            .expect("no panic")
            .expect("the Rust write lands");
        let (code, err) = py.finish();
        assert_eq!(code, 0, "{script} {args:?}: {err}");
        assert_eq!(
            w.events(),
            ["python blocked", "rust release", "python acquired"]
        );
    });
}

/// A `datg.py` write holds the lock while `rust` starts; it finishes only after the release.
/// `refused` is the datg verb that must be refused the lock meanwhile: `rust`'s own where it is one.
fn rust_waits_for_python(
    w: &World,
    scripts: &Path,
    py_verb: &[&str],
    refused: &[String],
    rust: impl FnOnce() -> (i32, String) + Send,
) {
    let mut py = w.python(scripts, "datg.py", &w.datg_args(py_verb), true);
    w.wait_event(&mut py, "python acquired");
    let before = w.bytes();
    thread::scope(|s| {
        let (started_tx, started_rx) = channel();
        let patient = s.spawn(move || {
            started_tx.send(()).expect("the test listens");
            rust()
        });
        started_rx.recv_timeout(BOUND).expect("the thread runs");
        // The kernel refuses this one the same lock while the patient one is on its way.
        let (code, err) = w.rust_datg(refused, Some("300"));
        assert_eq!(code, 2, "{refused:?} passed Python's lock: {err}");
        assert!(err.contains("ledger locked"), "{err}");
        assert!(!patient.is_finished(), "it ended under Python's lock");
        assert!(py.running(), "python let go too early");
        assert_eq!(w.bytes(), before, "Rust wrote under Python's lock");
        w.go();
        let (code, err) = patient.join().expect("no panic");
        assert_eq!(code, 0, "the patient Rust writer: {err}");
    });
    let (code, err) = py.finish();
    assert_eq!(code, 0, "datg.py: {err}");
}

/// Why: #12294 criterion 2: Python must wait for a lock held by Rust, and neither change may be lost.
/// What: `datg.py add` blocks on a held Rust add, is let in after it, and both items are in the state.
/// Test: this test.
#[test]
fn python_add_waits_for_a_rust_write() {
    const TEST: &str = "ledger_lock_exclusion::python_add_waits_for_a_rust_write";
    let Some(scripts) = scripts(TEST) else {
        return;
    };
    let mut tally = Tally::new(TEST, &["datg.py add"]);
    let w = World::new();
    let (v0, log0) = (w.version(), w.logged(0).len());
    python_waits_for_rust(&w, &scripts, "datg.py", &w.datg_args(&PY_ADD), RUST_ADD_OP);
    w.assert_both_adds(v0, log0, "Rust choice", "Python choice");
    tally.add("datg.py add", 1);
    tally.finish();
}

/// Why: #12294 criterion 2: the archive step must complete after a held lock is released.
/// What: each Python archive verb blocks on a held Rust close, then archives; every id is in one place.
/// Test: this test.
#[test]
fn python_archive_steps_wait_for_a_rust_write() {
    const TEST: &str = "ledger_lock_exclusion::python_archive_steps_wait_for_a_rust_write";
    let Some(scripts) = scripts(TEST) else {
        return;
    };
    let mut tally = Tally::new(TEST, &STEPS.map(|s| s.writer));
    for step in STEPS {
        if step.log_id == PARK.log_id && !has_park(TEST, &scripts) {
            continue;
        }
        let w = World::new();
        let (ids0, log0) = (w.ids(), w.logged(0).len());
        let (script, args) = w.step_args(step);
        python_waits_for_rust(&w, &scripts, script, &args, RUST_CLOSE_OP);
        w.assert_archived(step, &ids0, log0);
        tally.add(step.writer, 1);
    }
    tally.finish();
}

/// Why: the older tests either hold the lock from Rust or only race the two, so none shows this wait.
/// What: a Rust add started under a lock Python holds is unfinished until Python goes on; both items land.
/// Test: this test.
#[test]
fn rust_add_waits_for_a_python_write() {
    const TEST: &str = "ledger_lock_exclusion::rust_add_waits_for_a_python_write";
    let Some(scripts) = scripts(TEST) else {
        return;
    };
    let mut tally = Tally::new(TEST, &["datg.py add"]);
    let w = World::new();
    let (v0, log0) = (w.version(), w.logged(0).len());
    let add = w.datg_args(&RUST_ADD);
    rust_waits_for_python(&w, &scripts, &PY_ADD, &add, || {
        w.rust_datg(&add, Some(PATIENT_MS))
    });
    w.assert_both_adds(v0, log0, "Python choice", "Rust choice");
    tally.add("datg.py add", 1);
    tally.finish();
}

/// Why: the archive step runs from the Rust port after the cutover, beside Python writers.
/// What: each Rust archive verb waits for a held `datg.py close`, then archives; every id is in one place.
/// `prune` and `park-archive` are also the verb refused at a short limit under that lock.
/// Test: this test.
#[test]
fn rust_archive_steps_wait_for_a_python_write() {
    const TEST: &str = "ledger_lock_exclusion::rust_archive_steps_wait_for_a_python_write";
    let Some(scripts) = scripts(TEST) else {
        return;
    };
    let mut tally = Tally::new(TEST, &["datg.py close"]);
    for step in STEPS {
        let w = World::new();
        let (ids0, log0) = (w.ids(), w.logged(0).len());
        let refused = match w.step_args(step) {
            ("datg.py", args) => args,
            _ => w.datg_args(&RUST_ADD),
        };
        rust_waits_for_python(&w, &scripts, &PY_CLOSE, &refused, || w.rust_step(step));
        w.assert_archived(step, &ids0, log0);
        tally.add("datg.py close", 1);
    }
    tally.finish();
}

/// Why: a writer that cannot get the lock must never write.
/// What: under a lock that is never released, the Rust add and il-archive exit 2 at `LOCK_WAIT` naming
/// it; `datg.py` has no limit, so it still waits then and is killed. No file changes.
/// Test: this test.
#[test]
fn a_lock_never_released_lets_no_side_write() {
    const TEST: &str = "ledger_lock_exclusion::a_lock_never_released_lets_no_side_write";
    let Some(scripts) = scripts(TEST) else {
        return;
    };
    let mut tally = Tally::new(TEST, &["datg.py add"]);
    let w = World::new();
    let before = w.bytes();
    let paths = Paths::at(w.dir());
    let _held = lock(&paths, BOUND).expect("lock");
    let mut py = w.python(&scripts, "datg.py", &w.datg_args(&PY_ADD), false);
    w.wait_event(&mut py, "python blocked");
    let (_, archive_args) = w.step_args(&PM_LEDGER);
    let (add, archive) = thread::scope(|s| {
        let archive = s.spawn(|| w.rust_il_archive(&archive_args));
        (
            w.rust_datg(&w.datg_args(&RUST_ADD), None),
            archive.join().expect("no panic"),
        )
    });
    let text = format!(
        "ledger locked: {} is held by another writer (waited {} ms); nothing changed\n",
        paths.lock.display(),
        LOCK_WAIT.as_millis()
    );
    assert_eq!(add, (2, format!("datg: {text}")));
    assert_eq!(archive, (2, format!("error: {text}")));
    assert!(py.running(), "datg.py gave up; it has no limit");
    assert_eq!(w.events(), ["python blocked"]);
    drop(py);
    assert_eq!(w.bytes(), before, "a write without the lock");
    tally.add("datg.py add", 1);
    tally.finish();
}

/// Why: a lock that fails, rather than waits, must not lead to a write either.
/// What: with `.lock` a directory, `datg.py` exits 1 (a traceback) and the Rust exits 2; no file changes.
/// Test: this test.
#[test]
fn a_lock_that_cannot_be_opened_lets_no_side_write() {
    const TEST: &str = "ledger_lock_exclusion::a_lock_that_cannot_be_opened_lets_no_side_write";
    let Some(scripts) = scripts(TEST) else {
        return;
    };
    let mut tally = Tally::new(TEST, &["datg.py add"]);
    let w = World::new();
    let before = w.bytes();
    fs::create_dir(w.dir().join(".lock")).expect("mkdir");
    let (code, err) = w
        .python(&scripts, "datg.py", &w.datg_args(&PY_ADD), false)
        .finish();
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("IsADirectoryError"), "{err}");
    let (code, err) = w.rust_datg(&w.datg_args(&RUST_ADD), None);
    assert_eq!(code, 2, "{err}");
    assert!(err.starts_with("datg: open "), "{err}");
    assert_eq!(w.bytes(), before, "a write without the lock");
    tally.add("datg.py add", 1);
    tally.finish();
}

/// #12294: a gate run with no python3 on `PATH` fails and names it; a plain run skips.
#[test]
fn the_gate_names_a_missing_python() {
    let empty = tempfile::tempdir().expect("tempdir");
    assert_gate_names(
        "python_add_waits_for_a_rust_write",
        &[],
        &[("PATH", empty.path())],
        "python3 does not run",
    );
}

/// Why: with a `datg.py` that lacks `park-archive`, that archive step did not run and left no trace.
/// What: on a copy of the scripts with that verb renamed, a plain run prints its `SKIP:` line and a
/// gate run fails naming it.
/// Test: this test.
#[test]
fn the_gate_names_a_missing_park_archive() {
    const TEST: &str = "ledger_lock_exclusion::the_gate_names_a_missing_park_archive";
    let Some(scripts) = scripts(TEST) else { return };
    let old = tempfile::tempdir().expect("tempdir");
    for e in fs::read_dir(&scripts).expect("scripts") {
        let p = e.expect("entry").path();
        if p.extension().is_some_and(|x| x == "py") {
            let text = fs::read_to_string(&p).expect("script");
            let name = p.file_name().expect("a file name");
            fs::write(
                old.path().join(name),
                text.replace("park-archive", "park-gone"),
            )
            .expect("copy");
        }
    }
    assert_gate_names(
        "python_archive_steps_wait_for_a_rust_write",
        &[],
        &[("ARCHITECT_SCRIPTS", old.path())],
        "has no park-archive",
    );
}
