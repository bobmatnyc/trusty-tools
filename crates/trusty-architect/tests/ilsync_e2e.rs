//! #12294 W3e-3: `test_il_dashboard_sync.py`'s end-to-end tests, ported one to one.
//!
//! The Python tests run `datg.py` and `dashboard-db.py`; these run the Rust
//! ports (`trusty-architect-il datg`, `trusty-architect-dashboard-db`) as
//! the sync's children, in a temp checkout with a synthetic config. The
//! sync runs in process through `ilsync::cli::run`, except the overlap test,
//! which starts four `trusty-architect-il-jobs il-dashboard-sync` processes.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use trusty_architect::il::{Ctx, Json, Ledger, Where, resolve};
use trusty_architect::ilsync::cli::{Deps, run};
use trusty_architect::ilsync::pm::pm_sweep;
use trusty_architect::ilsync::run::Cx;
use trusty_architect::{FakeClock, SystemClock};

const IL_BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-il");
const DB_BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-dashboard-db");
const JOBS_BIN: &str = env!("CARGO_BIN_EXE_trusty-architect-il-jobs");
/// #12294: a made-up ledger code for the in-process runs, passed as `Deps::prefix`.
const CODE: &str = "zq";

/// A temp checkout: an IL at `il`, a dashboard at `q`, the config, the children.
struct World {
    _dir: tempfile::TempDir,
    d: PathBuf,
    ilp: PathBuf,
    root: PathBuf,
    env: Vec<(String, String)>,
    /// The IL code; the sync runs with `<code>-` as its prefix.
    code: String,
}

impl World {
    fn new() -> Self {
        Self::with_code(CODE)
    }

    fn with_code(code: &str) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path().canonicalize().expect("canonical");
        let (ilp, root) = (d.join("il"), d.join("q"));
        for p in [&ilp, &root, &d.join("tmp"), &d.join("pms")] {
            std::fs::create_dir_all(p).expect("mkdir");
        }
        std::fs::write(d.join("ARCHITECT.md"), "").expect("marker");
        let cfg = format!(
            r#"{{"owner_name": "Quinn", "projects_root": "{}", "claude_config_dir": "{}"}}"#,
            d.join("pms").display(),
            d.join("claude").display()
        );
        std::fs::write(d.join("architect.json"), cfg).expect("config");
        std::fs::write(
            d.join("rig.json"),
            r#"{"parked_projects": ["acme/parked"]}"#,
        )
        .expect("rig");
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let env = [
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", s(&d)),
            ("TMPDIR", s(&d.join("tmp"))),
            ("DATG_NOTIFY_CMD", "true".to_owned()),
            ("TRUSTY_MPM_ROOT", s(&d)),
            ("ARCHITECT_CONFIG", s(&d.join("architect.json"))),
            ("ARCHITECT_RIG_CONFIG", s(&d.join("rig.json"))),
            ("DASHBOARD_ROOT", s(&root)),
            ("IL_SYNC_LOG", s(&d.join("ow.jsonl"))),
            ("DATG_CMD", format!("{IL_BIN} datg")),
            ("DASHBOARD_DB_CMD", DB_BIN.to_owned()),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .to_vec();
        Self {
            _dir: dir,
            d,
            ilp,
            root,
            env,
            code: code.to_owned(),
        }
    }

    /// The ledger id `<code>-<rest>`.
    fn id(&self, rest: &str) -> String {
        format!("{}-{rest}", self.code)
    }

    fn cmd(&self, bin: &str) -> Command {
        let mut c = Command::new(bin);
        c.env_clear().current_dir(&self.d);
        c.envs(self.env.iter().map(|(k, v)| (k, v)));
        c
    }

    /// `datg.py --project <p> <args>`.
    fn datg_at(&self, p: &Path, args: &[&str]) -> Output {
        self.cmd(IL_BIN)
            .arg("datg")
            .arg("--project")
            .arg(p)
            .args(args)
            .output()
            .expect("datg")
    }

    fn datg(&self, args: &[&str]) -> Output {
        self.datg_at(&self.ilp, args)
    }

    /// `dashboard-db.py <args>`.
    fn db(&self, args: &[&str]) -> Output {
        self.cmd(DB_BIN).args(args).output().expect("db")
    }

    /// A fresh IL with the world's code and its goal `G01` mapped to `G01`.
    fn init(&self) {
        assert!(self.datg(&["init", "--code", &self.code]).status.success());
        let g = self.datg(&[
            "add", "G", "--title", "g", "--finish", "standing", "--maps", "G01",
        ]);
        assert!(g.status.success(), "{}", String::from_utf8_lossy(&g.stderr));
    }

    fn add_task(&self, title: &str) {
        let out = self.datg(&[
            "add",
            "T",
            "--done-when",
            "x",
            "--goal",
            &self.id("G01"),
            "--title",
            title,
        ]);
        assert!(
            out.status.success(),
            "{}{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        );
    }

    /// `il_dashboard_sync.py --il-project <il> <args>` in process: (stdout + stderr, code).
    fn sync(&self, args: &[&str]) -> (String, i32) {
        let mut argv = vec![
            "--il-project".to_owned(),
            self.ilp.to_string_lossy().into_owned(),
        ];
        argv.extend(args.iter().map(|a| (*a).to_owned()));
        let lookup = |k: &str| {
            self.env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        let prefix = self.id("");
        let deps = Deps {
            clock: &SystemClock,
            env: &lookup,
            environ: &self.env,
            checkout: Some(&self.d),
            datg: Vec::new(),
            dashboard: Vec::new(),
            lock_wait: Duration::from_secs(120),
            prefix: &prefix,
        };
        let out = run(&argv, &deps);
        (format!("{}{}", out.stdout, out.stderr), out.code)
    }

    fn items(&self) -> Vec<Json> {
        let out = self.db(&["list", "items"]);
        let v = Json::parse(&String::from_utf8_lossy(&out.stdout)).expect("items json");
        v.as_arr().expect("list").to_vec()
    }

    fn none_db(&self) -> String {
        self.d.join("none.db").to_string_lossy().into_owned()
    }
}

fn listing(p: &Path) -> Vec<String> {
    std::fs::read_dir(p)
        .expect("read_dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect()
}

// ---- class EndToEnd ----

#[test]
fn test_second_run_changes_nothing() {
    let w = World::new();
    w.init();
    w.add_task("sync me");
    let (dry, _) = w.sync(&["--dry-run"]);
    assert!(dry.contains("would_create=1"), "{dry}");
    assert!(listing(&w.root).is_empty(), "a dry run writes nothing");
    let (r1, _) = w.sync(&[]);
    assert!(r1.contains("create=1 close=0 errors=0"), "{r1}");
    let (r2, _) = w.sync(&[]);
    assert!(r2.contains("create=0 close=0 errors=0"), "{r2}");
}

#[test]
fn test_decision_without_task_is_created_once() {
    let w = World::new();
    w.init();
    let goal = w.id("G01");
    let out = w.datg(&[
        "add", "D", "--goal", &goal, "--title", "pick one", "--opts", "a*,b",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let (r1, _) = w.sync(&[]);
    let (r2, _) = w.sync(&[]);
    assert!(r1.contains("create=1 close=0 errors=0"), "{r1}");
    assert!(r2.contains("create=0 close=0 errors=0"), "{r2}");
}

// ---- class Concurrent ----

#[test]
fn test_overlapping_syncs_create_one_item_per_task() {
    // The binary runs with its own prefix, so this IL takes that code.
    let w = World::with_code(trusty_architect::ilsync::PREFIX.trim_end_matches('-'));
    w.init();
    w.add_task("race one");
    w.add_task("race two");
    let il = w.ilp.to_string_lossy().into_owned();
    let procs: Vec<_> = (0..4)
        .map(|_| {
            let mut c = w.cmd(JOBS_BIN);
            c.args(["il-dashboard-sync", "--il-project", &il]);
            c.stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            c.spawn().expect("spawn")
        })
        .collect();
    let outs: Vec<Output> = procs
        .into_iter()
        .map(|p| p.wait_with_output().expect("wait"))
        .collect();
    let shown: Vec<String> = outs
        .iter()
        .map(|o| {
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            )
        })
        .collect();
    assert!(outs.iter().all(|o| o.status.success()), "{shown:?}");
    let items = w.items();
    let mut il_ids: Vec<&str> = items
        .iter()
        .map(|x| x.get("data").expect("data").s("il"))
        .collect();
    il_ids.sort_unstable();
    let want = [w.id("T01"), w.id("T02")];
    assert_eq!(il_ids, want, "{shown:?}");
    let mut tasks: Vec<&str> = items
        .iter()
        .map(|x| x.get("data").expect("data").s("task"))
        .collect();
    tasks.sort_unstable();
    assert_eq!(tasks, want);
}

// ---- class PmSweep (the sweeps) ----

#[test]
fn test_sweep_needs_proposal_and_parked() {
    let w = World::new();
    assert!(w.datg(&["init", "--code", "ar"]).status.success());
    for (repo, code) in [("g/live", "live"), ("acme/parked", "parked")] {
        let p = w.d.join("pms").join(repo);
        std::fs::create_dir_all(&p).expect("mkdir");
        assert!(w.datg_at(&p, &["init", "--code", code]).status.success());
        assert!(
            w.datg_at(
                &p,
                &[
                    "add", "G", "--title", "g", "--finish", "standing", "--maps", "G01"
                ]
            )
            .status
            .success()
        );
        let goal = format!("{code}-G01");
        assert!(
            w.datg_at(&p, &["add", "D", "--goal", &goal, "--title", "no options"])
                .status
                .success()
        );
        let id = format!("{code}-D01");
        let up = w.datg_at(&p, &["update", &id, "--esc", "architect"]);
        assert!(
            up.status.success(),
            "{}",
            String::from_utf8_lossy(&up.stderr)
        );
    }
    let clock = FakeClock::new(1_800_000_000.0);
    let lookup = |k: &str| w.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let outf = w.d.join("needs.json");
    let cx = Cx {
        datg: vec![IL_BIN.to_owned(), "datg".to_owned()],
        db: vec![DB_BIN.to_owned()],
        environ: &w.env,
        db_root: None,
        clock: &clock,
        owner: "Quinn".to_owned(),
        parked: vec!["acme/parked".to_owned()],
        mirror_log: w.d.join("ow.jsonl"),
        needs_path: outf.clone(),
        il_schedule: w.d.join("il-schedule.json"),
        env: &lookup,
        lock_wait: Duration::from_secs(1),
        prefix: "zq-",
    };
    let mut out = String::new();
    let got = pm_sweep(&cx, &w.d.join("pms"), &mut Vec::new(), false, &mut out).expect("sweep");
    assert_eq!(got, (0, 0, vec!["live-D01".to_owned()]), "{out}");
    let needs = Json::parse(&std::fs::read_to_string(&outf).expect("needs")).expect("json");
    assert_eq!(
        needs.get("needs_proposal"),
        Some(&Json::parse(r#"["live-D01"]"#).expect("json"))
    );
}

#[test]
fn test_end_to_end_dry_run_then_create_once() {
    let w = World::new();
    let repo = w.d.join("pms/g/repo");
    std::fs::create_dir_all(&repo).expect("mkdir");
    assert!(w.datg(&["init", "--code", "ar"]).status.success());
    assert!(w.datg_at(&repo, &["init", "--code", "pm"]).status.success());
    assert!(
        w.datg_at(
            &repo,
            &[
                "add", "G", "--title", "g", "--finish", "standing", "--maps", "G01"
            ]
        )
        .status
        .success()
    );
    let out = w.datg_at(
        &repo,
        &[
            "add",
            "D",
            "--goal",
            "pm-G01",
            "--title",
            "pm question",
            "--opts",
            "a*,b",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        w.datg_at(&repo, &["update", "pm-D01", "--esc", "architect"])
            .status
            .success()
    );
    let pms = w.d.join("pms").to_string_lossy().into_owned();
    let (dry, _) = w.sync(&["--pm-root", &pms, "--dry-run"]);
    assert!(dry.contains("pm-sweep would create D for pm-D01"), "{dry}");
    assert!(listing(&w.root).is_empty());
    let (r1, _) = w.sync(&["--pm-root", &pms]);
    assert!(r1.contains("create=1"), "{r1}");
    let (r2, _) = w.sync(&["--pm-root", &pms]);
    assert!(r2.contains("create=0"), "{r2}");
}

// ---- class Mirror (the sync runs) ----

/// A `tasks.db` with the `msgs.model` column `open_ro` looks for.
fn usage_db(path: &Path) {
    let out = Command::new("sqlite3")
        .arg(path)
        .arg("CREATE TABLE msgs (session TEXT, model TEXT, in_tok INTEGER, out_tok INTEGER, ts TEXT);")
        .output()
        .expect("sqlite3 runs");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_sync_reports_a_failed_token_push_and_carries_on() {
    // The script's test makes `push` raise; here the push state is corrupt, a real failure of the push.
    let w = World::new();
    w.init();
    w.add_task("t");
    let db = w.d.join("t.db");
    usage_db(&db);
    let state = w.d.join("task-reconcile-push.json");
    std::fs::write(&state, "not json").expect("state");
    let root = w.root.to_string_lossy().into_owned();
    let (out, code) = w.sync(&["--root", &root, "--tasks-db", &db.to_string_lossy()]);
    assert!(out.contains("tokens: ERROR "), "{out}");
    assert!(
        out.contains("create=1"),
        "the rest of the sync still ran: {out}"
    );
    assert_eq!(code, 0);
    assert_eq!(
        std::fs::read_to_string(&state).expect("state"),
        "not json",
        "a failed push records no push time"
    );
}

#[test]
fn test_unreadable_tasks_db_skips_only_the_token_step() {
    let w = World::new();
    w.init();
    w.add_task("t");
    let garbage = w.d.join("garbage.db");
    std::fs::write(&garbage, "not a database ".repeat(20)).expect("garbage");
    std::fs::create_dir_all(w.d.join("adir.db")).expect("mkdir");
    let root = w.root.to_string_lossy().into_owned();
    for (n, path) in [w.d.join("missing/t.db"), garbage, w.d.join("adir.db")]
        .iter()
        .enumerate()
    {
        let (out, code) = w.sync(&["--root", &root, "--tasks-db", &path.to_string_lossy()]);
        assert_eq!(code, 0, "{out}");
        assert_eq!(out.matches("tokens: skipped").count(), 1, "{out}");
        assert!(
            out.contains(&format!("create={}", usize::from(n == 0))),
            "{out}"
        );
    }
}

#[test]
fn test_end_to_end_hand_edit_is_reverted_on_next_sync() {
    let w = World::new();
    w.init();
    w.add_task("mirror me");
    let paths = resolve(&Where {
        project: w.ilp.clone(),
        ..Where::default()
    })
    .expect("resolve");
    let op = Json::parse(
        &r#"{"op": "pulse", "id": "ID", "pct": "40", "progress_at": "2026-11-17T20:00:00Z", "est_in": "200", "est_out": "1000"}"#
            .replace("ID", &w.id("T01")),
    )
    .expect("op");
    let mut ctx = Ctx {
        clock: &SystemClock,
        env_session: String::new(),
        warnings: Vec::new(),
    };
    Ledger::new(paths)
        .write_ops(&mut ctx, &[op])
        .expect("pulse");
    let none = w.none_db();
    let (r1, _) = w.sync(&["--tasks-db", &none]);
    assert!(r1.contains("errors=0"), "{r1}");
    let (r2, _) = w.sync(&["--tasks-db", &none]);
    assert!(r2.contains("errors=0"), "{r2}");
    let items = w.items();
    let data = items[0].get("data").expect("data");
    assert_eq!(data.get("progress").expect("progress").i("pct"), Some(40));
    assert_eq!(data.get("tokens").expect("tokens").i("est_out"), Some(1000));
    let ver = items[0].i("version").expect("version").to_string();
    let edit = w.db(&[
        "--actor",
        "quinn",
        "update",
        "items",
        items[0].s("id"),
        "--if-version",
        &ver,
        "--json",
        r#"{"progress": {"pct": 5}}"#,
    ]);
    assert!(
        edit.status.success(),
        "{}",
        String::from_utf8_lossy(&edit.stderr)
    );
    let (r3, _) = w.sync(&["--tasks-db", &none]);
    assert!(r3.contains("overwrote hand edit"), "{r3}");
    let pct = w.items()[0]
        .get("data")
        .expect("data")
        .get("progress")
        .expect("progress")
        .i("pct");
    assert_eq!(pct, Some(40));
    assert!(
        std::fs::read_to_string(w.d.join("ow.jsonl"))
            .expect("log")
            .contains("pct")
    );
    let (r4, _) = w.sync(&["--tasks-db", &none]);
    assert!(!r4.contains("mirror"), "converged: {r4}");
}
