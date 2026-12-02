//! Parity of the `task_ingest.py` writer port with the frozen script (#12292, W3d1).
//!
//! Every expected value was printed by Python 3 running `task_ingest.py` and
//! `dashboard_tasks.py` on the synthetic worlds in
//! `tests/fixtures/tasks_track/w3d1b_scan.json` and `w3d1b_ingest.json`
//! (generator kept with the issue's notes). `sqlite3` comes from the host and
//! a test fails loudly when it is absent.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};
use trusty_architect::tasks::timeline::{Timeline, repo_datg_dirs};
use trusty_architect::tasks::track::dash_ctx::{Ctx, DashDocs, enc, tm_workspaces};
use trusty_architect::tasks::track::ingest::Ingest;
use trusty_architect::tasks::track::ingest_db::{Db, Lock};
use trusty_architect::tasks::track::ingest_scan::{
    Sticky, agent_head, bound_stamp, last_return, scan_bytes, task_b, tool_use_id, ts_of,
};
use trusty_architect::tasks::track::resolve::Resolver;
use trusty_architect::tasks::track::shadow::ShadowRoot;

fn fixture(name: &str) -> Value {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/tasks_track")
        .join(name);
    serde_json::from_slice(&std::fs::read(p).expect("fixture")).expect("fixture json")
}

fn w(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn sqlite_json(db: &Path, sql: &str) -> Vec<Value> {
    let out = Command::new("sqlite3")
        .arg("-json")
        .arg(db)
        .arg(sql)
        .output()
        .expect("the host sqlite3 is required");
    assert!(
        out.status.success(),
        "sqlite3 {sql}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    if text.trim().is_empty() {
        return Vec::new();
    }
    serde_json::from_str(&text).expect("sqlite3 json")
}

fn sh(db: &Path, sql: &str) {
    let ok = Command::new("sqlite3")
        .arg(db)
        .arg(sql)
        .status()
        .expect("the host sqlite3 is required");
    assert!(ok.success(), "sqlite3 {sql}");
}

#[test]
fn scan_bytes_matches_python() {
    let f = fixture("w3d1b_scan.json");
    let data = f["data"].as_str().expect("data").as_bytes();
    let now = f["now"].as_f64().expect("now");
    for case in f["scan"].as_array().expect("cases") {
        let s = &case["sticky_in"];
        let mut cur = Sticky {
            task: s["sticky_task"].as_str().map(str::to_owned),
            ts: s["sticky_ts"].as_f64(),
        };
        let kind = case["kind"].as_str().expect("kind");
        let (used, rows) = scan_bytes(
            &mut cur,
            data,
            kind,
            case["agent_task"].as_str(),
            now - 60.0 * 86400.0,
        );
        let got: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!([
                    r.mid, r.ts, r.out, r.raw, r.origin, r.usage[0], r.usage[1], r.usage[2],
                    r.model
                ])
            })
            .collect();
        assert_eq!(json!(used), case["used"], "{kind}");
        assert_eq!(Value::Array(got), case["rows"], "{kind} rows");
        assert_eq!(
            json!({"sticky_task": cur.task, "sticky_ts": cur.ts}),
            case["sticky_out"]
        );
    }
    for (s, want) in f["ts"].as_object().expect("ts") {
        assert_eq!(ts_of(s.as_bytes()), want.as_f64(), "_ts({s})");
    }
    for (s, want) in f["task_b"].as_object().expect("task_b") {
        assert_eq!(task_b(s.as_bytes()).as_deref(), want.as_str(), "TASK_B {s}");
    }
}

#[test]
fn last_return_matches_python() {
    let f = fixture("w3d1b_scan.json");
    for case in f["last_return"].as_array().expect("cases") {
        let data = case["data"].as_str().expect("data");
        assert_eq!(
            last_return(data.as_bytes()).as_deref(),
            case["ret"].as_str(),
            "{data}"
        );
    }
}

#[test]
fn agent_files_match_python() {
    let f = fixture("w3d1b_scan.json");
    let tmp = tempfile::tempdir().expect("tmp");
    for (rel, text) in f["agent_files"].as_object().expect("files") {
        w(&tmp.path().join(rel), text.as_str().expect("text"));
    }
    for (name, want) in f["heads"].as_object().expect("heads") {
        let p = tmp.path().join(format!("{name}.jsonl"));
        let (task, agent, what) = agent_head(&p);
        assert_eq!(
            json!([task, agent, what]),
            want["head"],
            "agent_head {name}"
        );
        assert_eq!(
            bound_stamp(&p).as_deref(),
            want["stamp"].as_str(),
            "bound_stamp {name}"
        );
        assert_eq!(
            tool_use_id(&p).as_deref(),
            want["tuid"].as_str(),
            "tool_use_id {name}"
        );
    }
}

/// The ingest world of `w3d1b_ingest.json`, built under `root`.
struct World {
    root: PathBuf,
    main: PathBuf,
    il: PathBuf,
}

impl World {
    fn build(root: &Path, f: &Value) -> Self {
        let e = enc(&root.to_string_lossy());
        for (rel, text) in f["files"].as_object().expect("files") {
            let text = text
                .as_str()
                .expect("text")
                .replace("<R>", &root.to_string_lossy());
            w(&root.join(rel.replace("<E>", &e)), &text);
        }
        Self {
            root: root.to_path_buf(),
            main: root.join(format!("projects/{e}-repos-repoA/s1.jsonl")),
            il: root.join("il"),
        }
    }

    fn resolver(&self) -> Resolver {
        let doc = |id: &str, coll: &str| -> Value {
            let mut d: Value = serde_json::from_slice(
                &std::fs::read(self.root.join(format!("store/{coll}/{id}.json"))).expect("doc"),
            )
            .expect("doc json");
            d.as_object_mut().expect("obj").remove("version");
            json!({"id": id, "data": d})
        };
        let docs = DashDocs {
            items: vec![doc("T9a", "items")],
            goals: vec![doc("G05", "goals")],
            sessions: Vec::new(),
        };
        let repos = self.root.join("repos");
        let dirs = repo_datg_dirs(&repos, "-arch", &self.il.join(".trusty-mpm/datg"));
        let ctx = Ctx::new(&docs, &self.il, Timeline::load(&dirs).expect("timeline"));
        Resolver::new(
            ctx,
            &self.il,
            &repos,
            tm_workspaces(&self.root.join("tmroot")),
            "-arch",
        )
    }

    fn snapshot(&self, db: &Path) -> Value {
        let r = self.root.to_string_lossy().into_owned();
        let e = enc(&r);
        let norm = |rows: Vec<Value>, cols: &[&str]| -> Value {
            Value::Array(
                rows.iter()
                    .map(|row| {
                        Value::Array(
                            cols.iter()
                                .map(|c| match &row[*c] {
                                    Value::String(s) => {
                                        Value::String(s.replace(&r, "<R>").replace(&e, "<E>"))
                                    }
                                    v => v.clone(),
                                })
                                .collect(),
                        )
                    })
                    .collect(),
            )
        };
        json!({
            "msgs": norm(sqlite_json(db, "SELECT m.msg_id, f.path, m.task_id, m.col, m.raw_task, m.origin, m.ts, m.out_tokens, m.in_tokens, m.cache_read, m.cache_write, m.model, m.src FROM msgs m JOIN files f ON f.id = m.file_id ORDER BY m.msg_id"),
                &["msg_id", "path", "task_id", "col", "raw_task", "origin", "ts", "out_tokens", "in_tokens", "cache_read", "cache_write", "model", "src"]),
            "files": norm(sqlite_json(db, "SELECT path, project, session, kind, agent, what, tm, transcript, agent_task, ret FROM files ORDER BY path"),
                &["path", "project", "session", "kind", "agent", "what", "tm", "transcript", "agent_task", "ret"]),
            "cursors": norm(sqlite_json(db, "SELECT path, offset, size, sticky_task, sticky_ts FROM cursors ORDER BY path"),
                &["path", "offset", "size", "sticky_task", "sticky_ts"]),
        })
    }
}

#[test]
fn ingest_file_matches_python() {
    // Covers `ingest_rejudges_a_changed_handback` and
    // `ingest_settle_reattributes_on_a_new_sig` in one replay of the script's run.
    let f = fixture("w3d1b_ingest.json");
    let x = &f["expected"];
    let now = f["now"].as_f64().expect("now");
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let world = World::build(&root, &f);
    let shadow = ShadowRoot::new(&root);
    let db = Db::connect(&shadow).expect("connect: needs the host sqlite3");
    let mut ing = Ingest::new(db.clone(), world.resolver(), now, 60);
    let mut n1 = 0;
    for q in Ingest::siblings(&world.main) {
        n1 += ing.file(&q).expect("file");
    }
    assert_eq!(json!(n1), x["n1"]);
    let mut res = world.resolver();
    assert_eq!(json!(res.sig()), x["sig1"], "Resolver.sig");
    assert_eq!(json!(ing.settle().expect("settle")), x["settle1"]);
    assert_eq!(
        world.snapshot(db.path()),
        x["snap1"],
        "after the first ingest"
    );
    let mut again = Ingest::new(db.clone(), world.resolver(), now, 60);
    let n_again: usize = Ingest::siblings(&world.main)
        .iter()
        .map(|q| again.file(q).expect("file"))
        .sum();
    assert_eq!(json!(n_again), x["n_again"], "unchanged files read nothing");
    // ingest_rejudges_a_changed_handback: a later final message names another task.
    let a1 = world
        .main
        .with_extension("")
        .join("subagents/agent-a1.jsonl");
    let mut text = std::fs::read_to_string(&a1).expect("a1");
    text.push_str(f["append"].as_str().expect("append"));
    std::fs::write(&a1, text).expect("append");
    let mut ing2 = Ingest::new(db.clone(), world.resolver(), now, 60);
    assert_eq!(json!(ing2.file(&a1).expect("file")), x["n2"]);
    assert_eq!(json!(ing2.settle().expect("settle")), x["settle2"]);
    assert_eq!(world.snapshot(db.path()), x["snap2"], "after the rejudge");
    // ingest_settle_reattributes_on_a_new_sig: a new open task changes the sig.
    let sp = world.il.join(".trusty-mpm/datg/state.json");
    let mut st: Value = serde_json::from_slice(&std::fs::read(&sp).expect("state")).expect("json");
    st["tasks"]
        .as_array_mut()
        .expect("tasks")
        .push(f["new_task"].clone());
    std::fs::write(&sp, st.to_string()).expect("state");
    let mut res3 = world.resolver();
    assert_eq!(json!(res3.sig() != res.sig()), x["sig_changed"]);
    let mut ing3 = Ingest::new(db.clone(), res3, now, 60);
    assert_eq!(json!(ing3.settle().expect("settle")), x["settle3"]);
    assert_eq!(world.snapshot(db.path()), x["snap3"]);
    let stats = Ingest::stats(&db).expect("stats");
    assert_eq!(format!("{stats}\n"), x["stats"].as_str().expect("stats"));
    // ingest_backfill_usage_rereads_model_null_rows
    sh(db.path(), "UPDATE msgs SET model=NULL WHERE msg_id='m1'");
    let mut ing4 = Ingest::new(db.clone(), world.resolver(), now, 60);
    let nb = ing4.backfill_usage(60).expect("backfill");
    let mb = sqlite_json(
        db.path(),
        "SELECT model, out_tokens FROM msgs WHERE msg_id='m1'",
    );
    assert_eq!(
        json!([nb, [mb[0]["model"], mb[0]["out_tokens"]]]),
        x["backfill"]
    );
    let names: Vec<String> = std::fs::read_dir(&root)
        .expect("read")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n == "shadow" || n.ends_with(".db"))
        .collect();
    assert_eq!(
        names,
        vec!["shadow".to_owned()],
        "the store lives under shadow/ only"
    );
}

#[test]
fn ingest_store_failure_keeps_the_cursor() {
    // #12292 item 5: a write that fails leaves the cursor where it was.
    let f = fixture("w3d1b_ingest.json");
    let now = f["now"].as_f64().expect("now");
    let tmp = tempfile::tempdir().expect("tmp");
    let root = std::fs::canonicalize(tmp.path()).expect("realpath");
    let world = World::build(&root, &f);
    let db = Db::connect(&ShadowRoot::new(&root)).expect("connect: needs the host sqlite3");
    let mut ing = Ingest::new(db.clone(), world.resolver(), now, 60);
    ing.file(&world.main).expect("first ingest");
    let cursor =
        |db: &Db| sqlite_json(db.path(), "SELECT offset FROM cursors")[0]["offset"].clone();
    let before = cursor(&db);
    sh(
        db.path(),
        "CREATE TRIGGER boom BEFORE INSERT ON msgs BEGIN SELECT RAISE(ABORT, 'boom'); END;",
    );
    let mut text = std::fs::read_to_string(&world.main).expect("main");
    text.push_str(&f["append"].as_str().expect("line").replace("s5", "m9"));
    std::fs::write(&world.main, text).expect("append");
    let err = ing
        .file(&world.main)
        .expect_err("the store refuses the row");
    assert!(err.contains("boom"), "{err}");
    assert_eq!(
        cursor(&db),
        before,
        "the cursor did not move past the failed write"
    );
    sh(db.path(), "DROP TRIGGER boom;");
    assert_eq!(
        ing.file(&world.main).expect("retry"),
        1,
        "the retry reads the same bytes again"
    );
}

#[test]
fn ingest_schema_and_migration_match_python() {
    let f = fixture("w3d1b_ingest.json");
    let m = &f["expected"]["migrate"];
    let tmp = tempfile::tempdir().expect("tmp");
    let shadow = ShadowRoot::new(tmp.path());
    std::fs::create_dir_all(shadow.dir()).expect("mkdir");
    let db = shadow.tasks_db();
    sh(&db, trusty_architect::tasks::track::ingest_db::SCHEMA_SQL);
    sh(
        &db,
        "INSERT INTO files(path, project, session, kind) VALUES ('/x/subagents/agent-1.jsonl','p','s','agent'), ('/x/s.jsonl','p','s','main');\
        INSERT INTO cursors VALUES ('/x/subagents/agent-1.jsonl',1,1,1.0,NULL,NULL), ('/x/s.jsonl',1,1,1.0,NULL,NULL);\
        INSERT INTO msgs(msg_id, file_id, task_id, ts, out_tokens, src) VALUES ('q', 2, 't', 1.0, 3, 'none');",
    );
    let d = Db::connect(&shadow).expect("connect migrates");
    Db::connect(&shadow).expect("a second connect is a no-op");
    let names = |t: &str| -> Value {
        Value::Array(
            sqlite_json(
                d.path(),
                &format!("SELECT name FROM pragma_table_info('{t}')"),
            )
            .iter()
            .map(|r| r["name"].clone())
            .collect(),
        )
    };
    assert_eq!(names("files"), m["files"]);
    assert_eq!(names("msgs"), m["msgs"]);
    let cur: Vec<Value> = sqlite_json(d.path(), "SELECT path FROM cursors ORDER BY path")
        .iter()
        .map(|r| r["path"].clone())
        .collect();
    assert_eq!(
        Value::Array(cur),
        m["cursors"],
        "stored subagent cursors are dropped"
    );
    let row = &sqlite_json(
        d.path(),
        "SELECT in_tokens, cache_read, cache_write, model, ing FROM msgs",
    )[0];
    assert_eq!(
        json!([
            row["in_tokens"],
            row["cache_read"],
            row["cache_write"],
            row["model"],
            row["ing"]
        ]),
        m["row"]
    );
}

#[test]
fn ingest_lock_is_exclusive() {
    let tmp = tempfile::tempdir().expect("tmp");
    let p = tmp.path().join("tasks.db.lock");
    let held = Lock::acquire(&p, std::time::Duration::ZERO)
        .expect("lock")
        .expect("free");
    let second = Lock::acquire(&p, std::time::Duration::from_millis(120)).expect("lock");
    assert!(second.is_none(), "a second ingest waits, then gives up");
    drop(held);
    assert!(
        Lock::acquire(&p, std::time::Duration::ZERO)
            .expect("lock")
            .is_some()
    );
}
