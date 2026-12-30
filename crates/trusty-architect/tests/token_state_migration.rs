//! Token ledger state persistence, import, export and rollback.
//!
//! Why: the Rust ledger's state must survive restarts in its own file,
//! start from a Python state without touching it, stay readable by the
//! Python ledger (the rollback), and never replace a state it could not
//! read.
//! What: one synthetic world (fixtures/token_state/token_state.json, from
//! gen_token_state.py at Architect 9222f6e13b) replayed through
//! `token_store` and `TokenLedger::open`; the store's lock and path rules;
//! the dashboard's persisted ledger. The Fail-Open regression is in
//! fixtures/token_state/fail_open.rs (pre-S2 API only).
//! Test: this file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::dashboard::serve::annotated::load_ledger_at;
use trusty_architect::tasks::track::cli::shadow_of;
use trusty_architect::tasks::track::token_ledger::TokenLedger;
use trusty_architect::tasks::track::token_store::{
    JsonFileStore, TokenState, TokenStore, TokenStoreError, dashboard_state_path, export_v1,
    import_python, python_state_path, refuse_python_path,
};

#[path = "fixtures/token_state/fail_open.rs"]
mod fail_open;

type Clock = Arc<Mutex<f64>>;

fn clock_fn(c: &Clock) -> Box<dyn Fn() -> f64 + Send + Sync> {
    let c = Arc::clone(c);
    Box::new(move || *c.lock().expect("clock"))
}

fn golden() -> Value {
    let p =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/token_state/token_state.json");
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("fixture json")
}

/// Pin a file's write time to `t` epoch seconds.
fn set_mtime(path: &Path, t: u64) {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(t);
    std::fs::File::options()
        .write(true)
        .open(path)
        .and_then(|f| f.set_modified(when))
        .expect("set mtime");
}

/// The golden's world in a temp dir: the transcripts under `base`, the
/// legacy Python state at `source` (`<root>/inbox/task-tokens-state.json`,
/// so `root` is its checkout), and the Rust store's path `rust`.
struct World {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    base: PathBuf,
    b: String,
    source: PathBuf,
    rust: PathBuf,
}

fn world(g: &Value) -> World {
    let tmp = tempfile::tempdir().expect("tmp");
    let root = tmp.path().to_path_buf();
    let base = root.join("tx");
    let b = base.to_string_lossy().into_owned();
    let mt = g["mtime"].as_u64().expect("mtime");
    for f in g["files"].as_array().expect("files") {
        let p = base.join(f["file"].as_str().expect("file"));
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        let text: String = f["lines"]
            .as_array()
            .expect("lines")
            .iter()
            .map(|l| format!("{}\n", l.as_str().expect("line")))
            .collect();
        std::fs::write(&p, text).expect("transcript");
        set_mtime(&p, mt);
    }
    let mut legacy = g["legacy"].clone();
    let files = legacy["files"].as_object().cloned().unwrap_or_default();
    legacy["files"] = Value::Object(
        files
            .into_iter()
            .map(|(k, v)| (k.replacen("B/", &format!("{b}/"), 1), v))
            .collect(),
    );
    let source = python_state_path(&root, &|_| None);
    std::fs::create_dir_all(source.parent().expect("inbox")).expect("inbox");
    std::fs::write(&source, legacy.to_string()).expect("legacy state");
    let rust = root.join("rust").join("state.json");
    World {
        _tmp: tmp,
        root,
        base,
        b,
        source,
        rust,
    }
}

/// A snapshot with the base written `B` and every non-null inode 0.
fn norm(text: &str, b: &str) -> Value {
    let mut d: Value = serde_json::from_str(text).expect("snapshot json");
    let files = d["files"].as_object().cloned().unwrap_or_default();
    let mut out = serde_json::Map::new();
    for (k, mut v) in files {
        if v.get("ino").is_some_and(|i| !i.is_null()) {
            v["ino"] = json!(0);
        }
        out.insert(k.replacen(&format!("{b}/"), "B/", 1), v);
    }
    d["files"] = Value::Object(out);
    d
}

/// Every row's turn count, summed.
fn turns(led: &TokenLedger) -> i64 {
    led.rows_ordered()
        .map(|(_, v)| v.get(5).copied().unwrap_or(0))
        .sum()
}

/// The golden's `readback` as this ledger answers it.
fn readback(led: &TokenLedger, g: &Value) -> Value {
    let now = g["now"].as_f64().expect("now");
    let tasks = g["readback"]["task_rows"].as_object().expect("task_rows");
    let rows: serde_json::Map<String, Value> = tasks
        .keys()
        .map(|t| {
            let r: Vec<Value> = led
                .task_rows(t)
                .into_iter()
                .map(|(h, s, c)| json!([h, s, c]))
                .collect();
            (t.clone(), Value::Array(r))
        })
        .collect();
    let share: BTreeMap<String, Value> = led
        .session_share(7.0 * 86400.0, Some(now))
        .into_iter()
        .map(|(s, (u, un, n))| (s, json!([u, un, n])))
        .collect();
    json!({"task_rows": rows, "session_share": share})
}

fn open(w: &World, clock: &Clock) -> TokenLedger {
    let store = JsonFileStore::exclusive(w.rust.clone()).expect("the store opens");
    TokenLedger::open(&w.base, Box::new(store), clock_fn(clock)).expect("the state loads")
}

/// Criterion 1: an import reads the Python state without writing it, and
/// the export is the Python ledger's own snapshot of it, byte for byte:
/// entries without `mtime`, `hi` or `skip` stay without them, the entry
/// with no `kind` and the key outside `PERSIST` are dropped.
#[test]
fn import_then_export_matches_python() {
    let g = golden();
    let w = world(&g);
    let before = std::fs::read(&w.source).expect("source");
    let mut store = JsonFileStore::exclusive(w.rust.clone()).expect("store");
    let state = import_python(&w.source, &mut store).expect("import");
    let want = g["import_snapshot"].as_str().expect("import_snapshot");
    let b = format!("{}/", w.b);
    assert_eq!(export_v1(state.view()).replace(&b, "B/"), want);
    let saved = std::fs::read_to_string(&w.rust).expect("the Rust state");
    assert_eq!(
        saved.replace(&b, "B/"),
        want,
        "the saved file is the export"
    );
    let clock: Clock = Arc::new(Mutex::new(g["now"].as_f64().expect("now")));
    let led = TokenLedger::open(&w.base, Box::new(store), clock_fn(&clock)).expect("open");
    assert_eq!(led.snapshot().replace(&b, "B/"), want);
    assert_eq!(
        std::fs::read(&w.source).expect("source"),
        before,
        "source unchanged"
    );
}

/// Criterion 2: save, drop, load, refresh over unchanged transcripts: no
/// row, turn or file entry changes, and the store leaves no temp file.
#[test]
fn restart_adds_zero_turns() {
    let g = golden();
    let w = world(&g);
    let clock: Clock = Arc::new(Mutex::new(g["now"].as_f64().expect("now")));
    let mut led = open(&w, &clock);
    assert!(led.refresh(None), "the first refresh reads the world");
    led.try_save_shadow(true).expect("save");
    let (n, snap) = (turns(&led), led.snapshot());
    assert!(n > 0, "turns were counted");
    drop(led);
    let mut led = open(&w, &clock);
    assert_eq!(led.snapshot(), snap, "the state loads as saved");
    *clock.lock().expect("clock") += 121.0; // one discovery period
    assert!(!led.refresh(None), "nothing changed");
    assert_eq!(turns(&led), n, "zero turns added");
    assert_eq!(led.snapshot(), snap);
    assert_eq!(led.generation, 0);
    let mut names: Vec<String> = std::fs::read_dir(w.rust.parent().expect("dir"))
        .expect("read dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["state.json", "state.json.lock"]);
}

/// Criterion 4: after an import and a refresh, the Rust ledger's state is
/// the Python ledger's (inodes aside), a restart reads nothing again, and
/// the rows a Python ledger reads back from that state equal the golden's.
/// With `TOKEN_STATE_EXPORT_DIR` set, the export is written there as
/// `export.json` for `gen_token_state.py check`.
#[test]
fn python_reads_the_rust_export() {
    let g = golden();
    let w = world(&g);
    let mut store = JsonFileStore::exclusive(w.rust.clone()).expect("store");
    import_python(&w.source, &mut store).expect("import");
    let clock: Clock = Arc::new(Mutex::new(g["now"].as_f64().expect("now")));
    let mut led = TokenLedger::open(&w.base, Box::new(store), clock_fn(&clock)).expect("open");
    let changed = led.refresh(None);
    assert_eq!(Some(changed), g["refresh"]["changed"].as_bool());
    assert_eq!(norm(&led.snapshot(), &w.b), g["refresh"]["snapshot"]);
    led.try_save_shadow(true).expect("save");
    drop(led);
    let mut led = open(&w, &clock);
    *clock.lock().expect("clock") += 121.0;
    assert_eq!(Some(led.refresh(None)), g["restart"]["changed"].as_bool());
    assert_eq!(norm(&led.snapshot(), &w.b), g["restart"]["snapshot"]);
    assert_eq!(readback(&led, &g), g["readback"]);
    if let Some(dir) = std::env::var_os("TOKEN_STATE_EXPORT_DIR") {
        std::fs::write(Path::new(&dir).join("export.json"), led.snapshot()).expect("export");
    }
}

/// Criterion 3: a corrupt or unknown-version state is an error from
/// `open` and from an import, and neither file changes.
#[test]
fn open_refuses_a_bad_state_and_leaves_it() {
    let tmp = tempfile::tempdir().expect("tmp");
    let base = tmp.path().join("tx");
    let cases: [(&str, &[u8]); 3] = [
        ("corrupt", br#"{"v":1,"rows":"#),
        ("unknown version", br#"{"v":2,"files":{},"rows":{}}"#),
        ("rows not an object", br#"{"v":1,"files":{},"rows":[]}"#),
    ];
    for (name, bytes) in cases {
        let p = tmp.path().join("state.json");
        std::fs::write(&p, bytes).expect("state");
        let store = JsonFileStore::exclusive(p.clone()).expect("store");
        let err = TokenLedger::open(&base, Box::new(store), Box::new(|| 1.0)).err();
        assert!(
            matches!(
                err,
                Some(TokenStoreError::Corrupt { .. } | TokenStoreError::Version { .. })
            ),
            "{name}: {err:?}"
        );
        assert_eq!(
            std::fs::read(&p).expect("state"),
            bytes,
            "{name}: unchanged"
        );
        let target = tmp.path().join("rust.json");
        let mut store = JsonFileStore::exclusive(target.clone()).expect("store");
        assert!(import_python(&p, &mut store).is_err(), "{name}: no import");
        assert!(!target.exists(), "{name}: nothing written");
        assert_eq!(
            std::fs::read(&p).expect("state"),
            bytes,
            "{name}: unchanged"
        );
    }
}

/// One writer: a second exclusive store is refused while the first is
/// open, a shared store cannot save then, and both work once it drops.
#[test]
fn one_writer_holds_the_state() {
    let tmp = tempfile::tempdir().expect("tmp");
    let p = tmp.path().join("s").join("state.json");
    let empty = TokenState::default();
    let mut first = JsonFileStore::exclusive(p.clone()).expect("first");
    assert!(matches!(
        JsonFileStore::exclusive(p.clone()),
        Err(TokenStoreError::Locked { .. })
    ));
    let mut shared = JsonFileStore::shared(p.clone());
    assert!(matches!(
        shared.save(empty.view()),
        Err(TokenStoreError::Locked { .. })
    ));
    assert!(!p.exists(), "the refused save wrote nothing");
    first.save(empty.view()).expect("the holder saves");
    assert_eq!(
        std::fs::read_to_string(&p).expect("state"),
        r#"{"files":{},"rows":{},"v":1}"#
    );
    assert_eq!(first.load(), Ok(Some(TokenState::default())));
    drop(first);
    shared
        .save(empty.view())
        .expect("a shared save once the holder is gone");
    JsonFileStore::exclusive(p).expect("free again");
}

/// The Rust ledger never writes `task_tokens.STATE_PATH`: the dashboard's
/// path is its own, a trial-store state that `SUPERVISOR_INBOX_DIR` turns
/// into the Python path is refused, and so is an import into the source.
#[test]
fn rust_never_writes_the_python_path() {
    let tmp = tempfile::tempdir().expect("tmp");
    let co = tmp.path();
    let none = |_: &str| -> Option<String> { None };
    let python = python_state_path(co, &none);
    assert_eq!(python, co.join("inbox/task-tokens-state.json"));
    assert_ne!(dashboard_state_path(co), python);
    assert!(dashboard_state_path(co).starts_with(co.join("local/cache/shadow")));
    let trial = shadow_of(co).token_state();
    assert_eq!(refuse_python_path(&trial, &python), Ok(()));
    let dir = shadow_of(co).dir().to_string_lossy().into_owned();
    let env = move |k: &str| (k == "SUPERVISOR_INBOX_DIR").then(|| dir.clone());
    let redirected = python_state_path(co, &env);
    assert_eq!(redirected, trial);
    assert!(matches!(
        refuse_python_path(&trial, &redirected),
        Err(TokenStoreError::PythonPath { .. })
    ));
    std::fs::create_dir_all(python.parent().expect("inbox")).expect("inbox");
    let bytes = br#"{"files":{},"rows":{},"v":1}"#;
    std::fs::write(&python, bytes).expect("python state");
    let mut at_source = JsonFileStore::shared(python.clone());
    assert!(matches!(
        import_python(&python, &mut at_source),
        Err(TokenStoreError::PythonPath { .. })
    ));
    assert_eq!(std::fs::read(&python).expect("python state"), bytes);
}

/// The dashboard ledger keeps its state across restarts at its own path:
/// the first start imports the Python state (left as it was), a second
/// dashboard on the same checkout runs in memory and writes nothing, and
/// a restart loads the saved state and adds no turn.
#[test]
fn dashboard_keeps_its_ledger_across_restarts() {
    let g = golden();
    let w = world(&g);
    let before = std::fs::read(&w.source).expect("source");
    let base = w.b.clone();
    let env = move |k: &str| (k == "TRANSCRIPT_BASE").then(|| base.clone());
    let now = g["now"].as_f64().expect("now");
    let start = || {
        load_ledger_at(&env, Arc::new(FakeClock::new(now)), Some(w.root.as_path()))
            .expect("a ledger")
            .0
    };
    let state = dashboard_state_path(&w.root);
    let led = start();
    let (n, snap) = {
        let mut l = led.lock().expect("ledger");
        assert!(l.refresh(None), "the first pass reads the world");
        assert_eq!(norm(&l.snapshot(), &w.b), g["refresh"]["snapshot"]);
        (turns(&l), l.snapshot())
    };
    assert_eq!(std::fs::read_to_string(&state).expect("saved"), snap);
    let second = start();
    assert!(second.lock().expect("ledger").files.is_empty(), "in memory");
    assert!(second.lock().expect("ledger").refresh(None));
    assert_eq!(std::fs::read_to_string(&state).expect("saved"), snap);
    drop((second, led));
    let led = start();
    let mut l = led.lock().expect("ledger");
    assert_eq!(l.snapshot(), snap, "loaded as saved");
    assert!(!l.refresh(None), "nothing reread");
    assert_eq!(turns(&l), n);
    assert_eq!(std::fs::read(&w.source).expect("source"), before);
}

/// A first start whose Python import fails writes no Rust state, so the
/// next start imports again: meanwhile the ledger counts the transcripts in
/// memory and saves nothing. Red on 3bf22fc800: the failure was a warn
/// line, the ledger opened the absent state as empty, and its first save
/// wrote it, so no later start imported.
#[test]
fn a_failed_import_writes_nothing_and_retries() {
    let g = golden();
    let w = world(&g);
    let good = std::fs::read(&w.source).expect("source");
    let bad = br#"{"v":1,"files":"#;
    std::fs::write(&w.source, bad).expect("a corrupt Python state");
    let base = w.b.clone();
    let env = move |k: &str| (k == "TRANSCRIPT_BASE").then(|| base.clone());
    let now = g["now"].as_f64().expect("now");
    let start = || {
        load_ledger_at(&env, Arc::new(FakeClock::new(now)), Some(w.root.as_path()))
            .expect("a ledger")
            .0
    };
    let state = dashboard_state_path(&w.root);
    let led = start();
    assert!(
        led.lock().expect("ledger").refresh(None),
        "counted in memory"
    );
    assert!(!state.exists(), "no Rust state in place of the import");
    assert_eq!(
        std::fs::read(&w.source).expect("source"),
        bad,
        "source unchanged"
    );
    drop(led);
    std::fs::write(&w.source, &good).expect("the Python state repaired");
    let led = start();
    let mut l = led.lock().expect("ledger");
    assert!(l.refresh(None));
    assert_eq!(
        norm(&l.snapshot(), &w.b),
        g["refresh"]["snapshot"],
        "imported"
    );
    assert!(state.is_file(), "saved once imported");
    assert_eq!(std::fs::read(&w.source).expect("source"), good);
}
