//! #12294 W3e-3: the error arms where the il_dashboard_sync port departs from the script.
//!
//! Each test drives a failure the script reads as success (or never
//! reaches) and checks the port reports it and writes nothing for it:
//! an unreadable PM log, a PM `show` that is not JSON, a config that does
//! not load, a lock another run holds. The failed token push is in
//! `ilsync_e2e.rs` (`test_sync_reports_a_failed_token_push_and_carries_on`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use trusty_architect::FakeClock;
use trusty_architect::ilsync::cli::{Deps, run};
use trusty_architect::ilsync::{acquire, lock_path};

const NOW: f64 = 1_800_000_000.0;

/// A datg / dashboard-db stand-in: every call is logged to `calls.log`;
/// `show` prints `show.json` (or `pm-show.txt` for a `--project` under
/// `pms`), `list items` prints `[]`, a create prints a new id.
const STUB: &str = r#"d=$(dirname "$0")
echo "$*" >> "$d/calls.log"
case "$*" in
  *pms/*show) cat "$d/pm-show.txt"; exit 0;;
  *show) cat "$d/show.json"; exit 0;;
  "list items") echo '[]'; exit 0;;
  *create*) echo '{"id": "N1", "version": 1}'; exit 0;;
esac
exit 0
"#;

struct World {
    _dir: tempfile::TempDir,
    d: PathBuf,
    env: Vec<(String, String)>,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let d = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir_all(d.join("tmp")).expect("mkdir");
        std::fs::write(d.join("stub.sh"), STUB).expect("stub");
        std::fs::write(
            d.join("show.json"),
            r#"{"code": "zq", "goals": [], "tasks": [], "items": []}"#,
        )
        .expect("show");
        let cfg = format!(
            r#"{{"owner_name": "Quinn", "projects_root": "{}", "claude_config_dir": "{}"}}"#,
            d.join("pms").display(),
            d.join("claude").display()
        );
        std::fs::write(d.join("architect.json"), cfg).expect("config");
        std::fs::write(d.join("rig.json"), r#"{"parked_projects": []}"#).expect("rig");
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let stub = format!("/bin/sh {}", d.join("stub.sh").display());
        let env = [
            ("PATH", "/usr/bin:/bin".to_owned()),
            ("HOME", s(&d)),
            ("TMPDIR", s(&d.join("tmp"))),
            ("TRUSTY_MPM_ROOT", s(&d)),
            ("ARCHITECT_CONFIG", s(&d.join("architect.json"))),
            ("ARCHITECT_RIG_CONFIG", s(&d.join("rig.json"))),
            ("DASHBOARD_ROOT", s(&d.join("q"))),
            ("IL_SYNC_LOG", s(&d.join("ow.jsonl"))),
            ("DATG_CMD", stub.clone()),
            ("DASHBOARD_DB_CMD", stub),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .to_vec();
        Self { _dir: dir, d, env }
    }

    /// A PM store at `pms/acme/app` whose ledger directory holds `state.json`.
    fn pm_store(&self) -> PathBuf {
        let datg = self.d.join("pms/acme/app/.trusty-mpm/datg");
        std::fs::create_dir_all(&datg).expect("mkdir");
        std::fs::write(datg.join("state.json"), "{}").expect("state");
        datg
    }

    fn sync(&self, args: &[&str]) -> (String, String, i32) {
        let argv: Vec<String> = ["--il-project", "il", "--tasks-db", ""]
            .iter()
            .chain(args)
            .map(|a| (*a).to_owned())
            .collect();
        let lookup = |k: &str| {
            self.env
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
        };
        let clock = FakeClock::new(NOW);
        let deps = Deps {
            clock: &clock,
            env: &lookup,
            environ: &self.env,
            checkout: Some(&self.d),
            datg: Vec::new(),
            dashboard: Vec::new(),
            lock_wait: Duration::from_millis(300),
            prefix: "zq-",
        };
        let out = run(&argv, &deps);
        (out.stdout, out.stderr, out.code)
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.d.join("calls.log")).unwrap_or_default()
    }
}

/// A PM ledger with one escalated question that has options: a sweep candidate.
const PM_SHOW: &str = r#"{"code": "ap", "items": [{"id": "ap-D01", "kind": "question", "status": "open",
  "title": "pick", "esc": "architect", "opts": [{"l": "a*|b", "rec": false}]}]}"#;

/// Why: the script skips a log it cannot read, so every item in the store reads as old and is mirrored.
/// What: a `log.jsonl` that is a directory fails the store: one line, one error, no create, exit 1.
/// Test: this test; the pre-fix variant (`unwrap_or_default` on `open_times`) creates the item.
#[test]
fn an_unreadable_pm_log_is_an_error_not_old() {
    let w = World::new();
    let datg = w.pm_store();
    std::fs::create_dir_all(datg.join("log.jsonl")).expect("unreadable log");
    std::fs::write(w.d.join("pm-show.txt"), PM_SHOW).expect("pm show");
    let (out, err, code) = w.sync(&["--pm-sweep"]);
    assert!(
        out.contains("pm-sweep acme/app: log unreadable: "),
        "{out}{err}"
    );
    assert!(
        out.ends_with("il_dashboard_sync: create=0 close=0 errors=1\n"),
        "{out}"
    );
    assert_eq!(code, 1);
    assert!(!w.calls().contains("create"), "{}", w.calls());
}

/// Why: the script reads a PM `show` that is not JSON as an empty store and says nothing.
/// What: the store is reported and counted as an error; the sync exits 1.
/// Test: this test.
#[test]
fn a_pm_show_that_is_not_json_is_an_error() {
    let w = World::new();
    w.pm_store();
    std::fs::write(w.d.join("pm-show.txt"), "datg: half a line").expect("pm show");
    let (out, err, code) = w.sync(&["--pm-sweep"]);
    assert!(
        out.contains("pm-sweep acme/app: show failed: not JSON ("),
        "{out}{err}"
    );
    assert!(out.ends_with("errors=1\n"), "{out}");
    assert_eq!(code, 1);
}

/// Why: the owner's name and the PM root come from config; a run on a bad config would guess them.
/// What: a config that does not load exits 1 before any child runs.
/// Test: this test.
#[test]
fn a_bad_config_exits_1_before_any_call() {
    let w = World::new();
    std::fs::write(w.d.join("architect.json"), "{not json").expect("config");
    let (out, err, code) = w.sync(&[]);
    assert_eq!((out.as_str(), code), ("", 1), "{err}");
    assert!(err.starts_with("il_dashboard_sync: "), "{err}");
    assert_eq!(w.calls(), "", "no child ran");
}

/// Why: overlapping runs each listed the dashboard before either created.
/// What: while another holder has the lock a real run prints the skip line,
/// exits 0 and runs no child.
/// Test: this test.
#[test]
fn a_held_lock_skips_the_run() {
    let w = World::new();
    let root = w.d.join("q").to_string_lossy().into_owned();
    let lookup = |k: &str| w.env.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    let held = acquire(&root, Duration::ZERO, &lookup)
        .expect("open")
        .expect("lock");
    let (out, _, code) = w.sync(&[]);
    assert_eq!(
        out,
        "il_dashboard_sync: another run held the lock for 0s; skipped\n"
    );
    assert_eq!(code, 0);
    assert_eq!(w.calls(), "");
    drop(held);
    let (out, _, code) = w.sync(&[]);
    assert!(
        out.ends_with("il_dashboard_sync: create=0 close=0 errors=0\n"),
        "{out}"
    );
    assert_eq!(code, 0);
}

/// Why: the lock is keyed on the store's real path, as the script's, so the port and the script exclude each other.
/// What: `lock_path` is `<TMPDIR>/il_dashboard_sync-<sha1(realpath)[:10]>.lock`; the hash is the script's.
/// Test: this test.
#[test]
fn lock_path_hashes_the_real_store_path() {
    let env = |k: &str| (k == "TMPDIR").then(|| "/tmp".to_owned());
    // `hashlib.sha1(os.path.realpath("/nonexistent-ilsync/oq").encode()).hexdigest()[:10]`
    let want = Path::new("/tmp/il_dashboard_sync-31fa17ab54.lock");
    assert_eq!(lock_path("/nonexistent-ilsync/oq", &env), want);
}
