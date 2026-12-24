//! Shared helpers for the routed-hook tests (#12599 PR 5): the route
//! golden's worlds (faults included), a routed run, a recording [`Effects`]
//! and a file-tree snapshot.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use trusty_architect::FakeClock;
use trusty_architect::hooks::cli::{self, Printed};
use trusty_architect::hooks::footer_cycle::STATE_REL;
use trusty_architect::hooks::live_writes::Effects;
use trusty_architect::hooks::route::{self, run_with};
use trusty_architect::hooks::rules::RuleSet;
use trusty_architect::profiles::{RunReply, Runner};
use trusty_architect::secondary::cli::Options;

/// What a [`FakeEffects`] saw.
#[derive(Debug, Default)]
pub struct Seen {
    /// `[python3, <checkout>/scripts/model_cases.py, run-tick]` per spawn.
    pub spawned: Vec<Vec<String>>,
    /// The text of each apply.
    pub applied: Vec<String>,
    /// The argv of each dashboard-db run.
    pub runs: Vec<Vec<String>>,
}

/// Records every child the hooks would start and starts none. `apply`
/// answers every apply; `run` answers every dashboard-db run.
pub struct FakeEffects {
    pub seen: Mutex<Seen>,
    pub apply: Result<(), String>,
    pub run: fn(&[String]) -> RunReply,
}

impl Default for FakeEffects {
    fn default() -> Self {
        Self {
            seen: Mutex::default(),
            apply: Ok(()),
            run: |_| RunReply::Failed("no dashboard-db in this test".into()),
        }
    }
}

impl FakeEffects {
    /// The calls seen so far, drained.
    pub fn take(&self) -> Seen {
        std::mem::take(&mut *self.seen.lock().expect("seen"))
    }
}

impl Effects for FakeEffects {
    fn apply_block(&self, _: &Path, text: &str) -> Result<(), String> {
        self.seen
            .lock()
            .expect("seen")
            .applied
            .push(text.to_owned());
        self.apply.clone()
    }

    fn spawn_tick(&self, checkout: &Path, _: File) -> std::io::Result<()> {
        let script = checkout.join("scripts/model_cases.py");
        self.seen.lock().expect("seen").spawned.push(vec![
            "python3".into(),
            script.to_string_lossy().into_owned(),
            "run-tick".into(),
        ]);
        Ok(())
    }

    fn runner(&self) -> &dyn Runner {
        self
    }
}

impl Runner for FakeEffects {
    fn run(&self, argv: &[String], _: Option<&[(String, String)]>, _: Duration) -> RunReply {
        self.seen.lock().expect("seen").runs.push(argv.to_vec());
        (self.run)(argv)
    }
}

/// Every file under `root` (relative path, text). A file that is not UTF-8
/// reads as `<binary>`.
pub fn tree(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                let text = std::fs::read(&p)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| "<binary>".into());
                out.insert(rel.to_string_lossy().into_owned(), text);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// The files that changed from `before` to `after`: text, or `None` when deleted.
pub fn changed(
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> BTreeMap<String, Option<String>> {
    let mut out = BTreeMap::new();
    for k in before.keys().chain(after.keys()) {
        if before.get(k) != after.get(k) {
            out.insert(k.clone(), after.get(k).cloned());
        }
    }
    out
}

/// A dashboard store's `.lock` without the Rust writer-class claim lines
/// (#12029 AC2: `writer <class> <coll>`), which the Python store never writes
/// or reads; the one named difference in a files-written comparison.
pub fn without_claims(rel: &str, text: Option<String>) -> Option<String> {
    if !rel.ends_with("owner-queue/.lock") {
        return text;
    }
    text.map(|t| {
        t.lines()
            .filter(|l| !l.starts_with("writer "))
            .map(|l| format!("{l}\n"))
            .collect()
    })
}

pub fn golden() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/hooks/golden_route.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("golden")).expect("golden json")
}

pub fn text<'v>(v: &'v Value, key: &str) -> &'v str {
    v[key]
        .as_str()
        .unwrap_or_else(|| panic!("{key} is not a string"))
}

/// The case's world in a checkout whose path has the golden's `w_len` characters.
pub fn world(g: &Value, case: &Value) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tmp");
    let root = dir.path().canonicalize().expect("canonical");
    let len = usize::try_from(g["w_len"].as_u64().expect("w_len")).expect("len");
    let pad = len - root.to_str().expect("utf-8 path").len() - "/w".len();
    let w = root.join(format!("w{}", "x".repeat(pad)));
    // The transcript folder name of a session whose cwd is the checkout.
    let proj = w.to_str().expect("utf-8 path").replace(['/', '.'], "-");
    for (rel, body) in case["files"].as_object().expect("files") {
        let p = w.join(rel.replace("<PROJ>", &proj));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, fill(body.as_str().expect("file text"), &w)).expect("write");
    }
    std::fs::create_dir_all(w.join(".trusty-mpm")).expect("spill dir");
    for f in case["faults"].as_array().into_iter().flatten() {
        fault(
            &w,
            f[0].as_str().expect("fault op"),
            f[1].as_str().expect("fault path"),
        );
    }
    assert_eq!(w.to_str().expect("utf-8 path").len(), len);
    (dir, w)
}

pub fn fill(s: &str, w: &Path) -> String {
    s.replace("<W>", w.to_str().expect("utf-8 path"))
}

/// What one routed run printed, wrote and started.
pub struct Run {
    pub out: Printed,
    pub writes: BTreeMap<String, Option<String>>,
    pub seen: Seen,
}

/// The case's payload routed through `set` in `w`, as the binary routes it,
/// with what it wrote (writer-class claims and the footer-cycle counter
/// [`STATE_REL`] dropped; the Python writes neither) and started.
pub fn routed(g: &Value, case: &Value, w: &Path, set: &RuleSet) -> Run {
    routed_with(g, case, w, set, &FakeEffects::default(), &[])
}

/// [`routed`] with `fx` and `extra` variables, which win over the golden's.
pub fn routed_with(
    g: &Value,
    case: &Value,
    w: &Path,
    set: &RuleSet,
    fx: &FakeEffects,
    extra: &[(&str, &str)],
) -> Run {
    let mut before = tree(w);
    before.remove(STATE_REL);
    let out = route_once(g, case, w, set, fx, extra);
    let after = tree(w)
        .into_iter()
        .filter(|(k, _)| k != STATE_REL)
        .filter_map(|(k, v)| without_claims(&k, Some(v)).map(|v| (k, v)))
        .collect();
    Run {
        out,
        writes: changed(&before, &after),
        seen: fx.take(),
    }
}

fn route_once(
    g: &Value,
    case: &Value,
    w: &Path,
    set: &RuleSet,
    fx: &FakeEffects,
    extra: &[(&str, &str)],
) -> Printed {
    let tmux = case["tmux"].as_str().map(str::to_owned);
    let mut vars: Vec<(String, String)> = extra
        .iter()
        .map(|(k, v)| ((*k).to_owned(), fill(v, w)))
        .collect();
    vars.extend(vec![
        (
            "HOME".to_owned(),
            w.join("no-home").to_string_lossy().into_owned(),
        ),
        ("TZ".to_owned(), "UTC".to_owned()),
        ("ARCHITECT_HOOKS_SOURCES".to_owned(), "live".to_owned()),
    ]);
    let mut add = |set: &Value| {
        for (k, v) in set.as_object().expect("env") {
            vars.push((k.clone(), fill(v.as_str().expect("env value"), w)));
        }
    };
    add(&g["env"]);
    if tmux.is_some() {
        add(&g["tmux_env"]);
    }
    let lookup = vars.clone();
    let env = move |k: &str| lookup.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let pane = |_: &str| tmux.clone();
    let deps = cli::Deps {
        env: &env,
        cwd: w,
        checkout: Some(w),
        clock: Arc::new(FakeClock::new(g["now"].as_f64().expect("now"))),
        pane_session: &pane,
        effects: fx,
    };
    let session = |_: Option<Duration>| tmux.clone();
    let guard = Options::resolve(vars, Some(w.to_path_buf()));
    let r = route::Deps {
        hooks: &deps,
        session: &session,
        guard: &guard,
        started: Instant::now(),
    };
    run_with(fill(text(case, "stdin"), w).as_bytes(), set, &r)
}

pub fn entries(case: &Value) -> &Vec<Value> {
    case["entries"].as_array().expect("entries")
}

/// `gen_route.py`'s `fault`: `file` puts a file `x` at `rel`, `dir` a
/// directory, `rm` removes what is there.
pub fn fault(w: &Path, op: &str, rel: &str) {
    let p = w.join(rel);
    if p.is_dir() {
        std::fs::remove_dir_all(&p).expect("rm dir");
    } else if p.exists() {
        std::fs::remove_file(&p).expect("rm file");
    }
    match op {
        "file" => {
            std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
            std::fs::write(&p, "x").expect("fault file");
        }
        "dir" => std::fs::create_dir_all(&p).expect("fault dir"),
        _ => assert_eq!(op, "rm", "fault op"),
    }
}

/// The golden case named `name`.
pub fn case<'g>(g: &'g Value, name: &str) -> &'g Value {
    g["cases"]
        .as_array()
        .expect("cases")
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no golden case {name}"))
}
