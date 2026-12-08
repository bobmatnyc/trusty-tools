//! The replay driver's mirror for `dashboard_add` and `dashboard_remind` (#12029 P2i).
//!
//! Why: neither module has a command line (the dashboard server calls
//! them), so the recordings run `tests/fixtures/replay/dashboard_add/driver.py`
//! case by case against the frozen modules, with every ledger answer
//! scripted (ruling Q4); the port replays the same lists.
//! What: [`replay_cases`] runs each `{"op": ...}` of `CASES.json` and prints
//! `case <i> <op>`, every ledger call ([`Scripted`]: `datg <argv>` and
//! `stdin <ops>`), then the answer. `dashboard-db` creates run in process
//! through [`InProcessDb`] with the working directory as its checkout.
//! Test: `dashboard_add_recordings_replay_clean_against_the_port`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::item::{derived_instruction, new_item, park_body};
use super::ledger::{Fault, InProcessDb, Ledger, Ran, timeout_text};
use super::{Add, Reply, int_field, post, text_field};
use crate::clock::Clock;
use crate::dashboard::store::py::{Options, PyStore, PyStoreError, file_op, sorted};
use crate::pyjson_file::read_text;
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{dumps, get, int_text, py_str};
use crate::spec_drift::Outcome;

fn s<'a>(c: &'a PyValue, k: &str) -> &'a str {
    match get(c, k) {
        Some(PyValue::Str(v)) => v,
        _ => "",
    }
}

/// `json.dumps(v, sort_keys=True, ensure_ascii=False)`.
fn json(v: &PyValue) -> String {
    dumps(&sorted(v), None, false)
}

/// The driver's line for a reply.
pub(crate) fn reply_line(r: &Reply) -> String {
    match r {
        Reply::Sent(status, body) => format!("{status} {}", json(body)),
        Reply::Err(status, code, msg) => format!("{status} {code}: {msg}"),
        Reply::Uncaught(line) => format!("uncaught {line}"),
    }
}

/// The scripted ledger: each call printed, each answer taken in order.
pub(crate) struct Scripted {
    answers: RefCell<VecDeque<PyValue>>,
    /// The printed calls.
    pub(crate) lines: RefCell<Vec<String>>,
}

impl Scripted {
    /// A ledger answering `answers` in order.
    pub(crate) fn new(answers: Vec<PyValue>) -> Self {
        Self {
            answers: RefCell::new(answers.into()),
            lines: RefCell::new(Vec::new()),
        }
    }

    /// How many answers no call took.
    pub(crate) fn unused(&self) -> usize {
        self.answers.borrow().len()
    }
}

impl Ledger for Scripted {
    fn call(&self, argv: &[String], stdin: Option<&str>) -> Result<Ran, Fault> {
        let list = PyValue::List(argv.iter().map(|a| PyValue::Str(a.clone())).collect());
        let mut lines = self.lines.borrow_mut();
        lines.push(format!("datg {}", dumps(&list, None, false)));
        if let Some(input) = stdin {
            lines.push(format!("stdin {input}"));
        }
        let Some(a) = self.answers.borrow_mut().pop_front() else {
            return Err(Fault::Uncaught(
                "RuntimeError: no scripted datg answer".into(),
            ));
        };
        if get(&a, "argv").is_some_and(|want| *want != list) {
            lines.push("argv mismatch".into());
        }
        match s(&a, "raise") {
            "timeout" => return Err(Fault::Timeout(timeout_text(argv))),
            "oserror" => {
                return Err(Fault::Os(
                    "[Errno 2] No such file or directory: 'datg'".into(),
                ));
            }
            _ => {}
        }
        let stdout = match get(&a, "state") {
            Some(st) => dumps(st, Some(1), false) + "\n",
            None => s(&a, "stdout").to_owned(),
        };
        let rc = match get(&a, "rc") {
            Some(PyValue::Int(PyInt::Small(n))) => i32::try_from(*n).unwrap_or(1),
            _ => 0,
        };
        Ok(Ran {
            rc,
            stdout,
            stderr: s(&a, "stderr").to_owned(),
        })
    }
}

struct Driver {
    cwd: PathBuf,
    stores: std::collections::BTreeMap<String, PyStore>,
    clock: Arc<dyn Clock + Send + Sync>,
    stderr: String,
}

fn uncaught(line: &str) -> Vec<String> {
    vec![format!("uncaught {line}")]
}

impl Driver {
    fn store(&self, c: &PyValue) -> Result<&PyStore, String> {
        let name = get(c, "store").map_or_else(|| "s".to_owned(), py_str);
        self.stores
            .get(&name)
            .ok_or_else(|| format!("KeyError: {}", crate::pystr::py_repr(&name)))
    }

    fn now_text(&self) -> String {
        crate::il::time::fmt_sec(self.clock.now_unix().floor() as i64)
    }

    /// One case's lines; `ledger` takes the case's scripted answers.
    fn answer(&mut self, c: &PyValue, ledger: &Scripted) -> Result<Vec<String>, String> {
        let store_err = |e: PyStoreError| format!("{}: {e}", e.class());
        let null = PyValue::Null;
        match s(c, "op") {
            "new" => {
                let opts = Options {
                    fmt: get(c, "fmt")
                        .filter(|v| matches!(v, PyValue::Str(_)))
                        .map(py_str),
                    ..Options::default()
                };
                let env = |k: &str| std::env::var(k).ok();
                let st = PyStore::new(
                    s(c, "root"),
                    opts,
                    &env,
                    &self.cwd,
                    self.cwd.join("schemas/dashboard"),
                    self.clock.clone(),
                )
                .map_err(store_err)?;
                let name = get(c, "name").map_or_else(|| "s".into(), py_str);
                self.stores.insert(name, st);
                Ok(vec!["ok".into()])
            }
            "derived_instruction" => Ok(vec![json(&PyValue::Str(derived_instruction(
                get(c, "title"),
                get(c, "done_when"),
            )?))]),
            "park_body" => Ok(vec![json(&park_body(
                get(c, "note").cloned().unwrap_or(PyValue::Null),
                get(c, "now").cloned().unwrap_or(PyValue::Null),
            ))]),
            "new_item" => {
                let il = get(c, "il").filter(|v| !matches!(v, PyValue::Null));
                let prefix = get(c, "goal_prefix").map_or_else(|| "ar-".to_owned(), py_str);
                let mut warn = String::new();
                let doc = new_item(
                    get(c, "task").unwrap_or(&null),
                    &prefix,
                    il,
                    &self.now_text(),
                    &mut warn,
                );
                self.stderr.push_str(&warn);
                Ok(vec![json(&doc?)])
            }
            "text" => {
                let limit = match get(c, "limit") {
                    Some(PyValue::Int(PyInt::Small(n))) => usize::try_from(*n).unwrap_or(0),
                    _ => 0,
                };
                let required = matches!(get(c, "required"), Some(PyValue::Bool(true)));
                let v = text_field(
                    get(c, "body").unwrap_or(&null),
                    s(c, "key"),
                    required,
                    limit,
                )
                .map_err(|e| format!("AddError: {e}"))?;
                Ok(vec![json(&PyValue::Str(v))])
            }
            "int" => {
                let n = |k: &str| match get(c, k) {
                    Some(PyValue::Int(PyInt::Small(n))) => *n,
                    _ => 0,
                };
                let body = get(c, "body").unwrap_or(&null);
                let v = int_field(body, s(c, "key"), n("lo"), n("hi"))
                    .map_err(|e| format!("AddError: {e}"))?;
                Ok(vec![v.map_or_else(
                    || "null".into(),
                    |_| json(get(body, s(c, "key")).unwrap_or(&null)),
                )])
            }
            "remind" => Ok(vec![crate::dashboard::pyremind::cases::answer(
                ledger,
                c,
                self.clock.now_unix(),
            )]),
            "set" => {
                let st = self.store(c)?;
                let (coll, id) = (
                    PyValue::Str(s(c, "coll").into()),
                    PyValue::Str(s(c, "id").into()),
                );
                st.set(&coll, &id, get(c, "data"), None, None)
                    .map_err(store_err)?;
                Ok(vec!["ok".into()])
            }
            "docs" => {
                let st = self.store(c)?;
                let docs = st
                    .list_docs(&PyValue::Str(s(c, "coll").into()), None, None, false, None)
                    .map_err(store_err)?;
                Ok(docs
                    .iter()
                    .map(|d| format!("{} {} {}", d.id, int_text(&d.version), json(&d.data)))
                    .collect())
            }
            "steers" => {
                let st = self.store(c)?;
                let docs = st
                    .list_docs(&PyValue::Str("il_steers".into()), None, None, false, None)
                    .map_err(store_err)?;
                for d in &docs {
                    let path = Path::new(&st.root)
                        .join("il_steers")
                        .join(format!("{}.json", d.id));
                    std::fs::remove_file(&path).map_err(|e| format!("OSError: {e}"))?;
                }
                let mut lines: Vec<String> = docs.iter().map(|d| json(&d.data)).collect();
                lines.sort();
                Ok(lines)
            }
            "add" => {
                let st = self.store(c)?;
                let env = |k: &str| std::env::var(k).ok();
                let db = InProcessDb {
                    checkout: self.cwd.clone(),
                    cwd: self.cwd.clone(),
                    env: &env,
                    clock: self.clock.clone(),
                };
                let a = Add {
                    store: st,
                    il: s(c, "il"),
                    ledger,
                    db: &db,
                    clock: self.clock.as_ref(),
                    stderr: RefCell::new(String::new()),
                };
                let r = post(&a, get(c, "body").unwrap_or(&null));
                self.stderr.push_str(&a.stderr.borrow());
                Ok(vec![reply_line(&r)])
            }
            other => Err(format!("KeyError: {}", crate::pystr::py_repr(other))),
        }
    }
}

/// Why: the one entry `examples/replay_port.rs dashboard_add` dispatches to.
/// What: see the module doc.
/// Test: `dashboard_add_recordings_replay_clean_against_the_port`.
pub fn replay_cases(args: &[String], clock: Arc<dyn Clock + Send + Sync>) -> Outcome {
    let done = |stdout: String, stderr: String, code: i32| Outcome {
        stdout,
        stderr,
        code,
    };
    let [path] = args else {
        return done(String::new(), "usage: driver.py CASES.json\n".into(), 2);
    };
    let cases = match read_text(Path::new(path)).map(|t| loads(&t)) {
        Ok(Ok(PyValue::List(cases))) => cases,
        _ => return done(String::new(), format!("cannot read {path}\n"), 1),
    };
    let mut d = Driver {
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        stores: std::collections::BTreeMap::new(),
        clock,
        stderr: String::new(),
    };
    let mut stdout = String::new();
    for (i, case) in cases.iter().enumerate() {
        stdout.push_str(&format!("case {i} {}\n", s(case, "op")));
        let answers = match get(case, "datg") {
            Some(PyValue::List(l)) => l.clone(),
            _ => Vec::new(),
        };
        let ledger = Scripted::new(answers);
        let lines = match file_op(case) {
            Some(r) => r.unwrap_or_else(|e| uncaught(&format!("{}: {e}", e.class()))),
            None => d.answer(case, &ledger).unwrap_or_else(|e| uncaught(&e)),
        };
        for l in ledger.lines.borrow().iter().chain(&lines) {
            stdout.push_str(&format!("  {l}\n"));
        }
        if ledger.unused() > 0 {
            stdout.push_str(&format!("  unused {}\n", ledger.unused()));
        }
        for st in d.stores.values() {
            d.stderr.push_str(&st.take_stderr());
        }
    }
    done(stdout, d.stderr, 0)
}
