//! #12087: every failure arm of the runtime selftest, and the two rules the
//! recordings cannot show: the canary's named root and the live Rust poller.
//!
//! Each test runs the library's command line on a temp checkout whose
//! children are shell stubs. The stubs log their name to `calls`, so a test
//! can prove that a check started nothing. Needs `sqlite3` on `PATH`.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use trusty_architect::runtime_selftest::{Commands, Limits, Options, run};
use trusty_architect::writers::Outcome;
use trusty_architect::{FakeClock, ilsync};

// #12153: stubs go through the crate's one ETXTBSY-safe writer.
mod exec_stub;

const NOW: u64 = 1_795_784_400;
const TITLE: &str = "selftest canary 1795784400";

/// A temp checkout and its stub programs.
struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    bin: PathBuf,
    limits: Limits,
}

impl World {
    /// Stubs on which the canary's round trip passes: the first apply (`new:`)
    /// makes both items, the second (`close:`) marks them done.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        let root = dir.path().canonicalize().expect("real path");
        let (bin, root) = (root.join("bin"), root.join("co"));
        for d in [
            "local/il",
            "local/owner-queue",
            "local/cache",
            "local/meta",
            "inbox",
            "scripts",
        ] {
            std::fs::create_dir_all(root.join(d)).expect("dirs");
        }
        std::fs::create_dir_all(&bin).expect("bin");
        let w = Self {
            _dir: dir,
            root,
            bin,
            limits: Limits {
                child: Duration::from_secs(20),
                http: Duration::from_secs(5),
                guards: Duration::from_secs(20),
            },
        };
        w.stub(
            "python",
            "case \"$*\" in *apply_block*) ;; *) exit 0;; esac\n\
             if grep -q '^close:'; then touch closed; else touch applied; fi",
        );
        w.stub("datg", &w.ledger_stub());
        w.stub("db", &w.db_stub());
        w.stub("sync", "echo 'would_create=0 would_close=0'");
        w.stub("ps", "");
        w
    }

    fn db_stub(&self) -> String {
        format!(
            "case \"$1\" in --actor) exit 0;; esac\n[ -f applied ] || {{ echo '[]'; exit 0; }}\n\
             s=open; [ -f closed ] && s=done\n\
             echo \"[{{\\\"id\\\": \\\"D01\\\", \\\"data\\\": {{\\\"title\\\": \\\"{TITLE}\\\", \\\"status\\\": \\\"$s\\\"}}}}]\""
        )
    }

    fn ledger_stub(&self) -> String {
        format!(
            "if [ -f applied ]; then echo '{{\"items\": [{{\"id\": \"zq-D05\", \"title\": \"{TITLE}\"}}]}}'; \
             else echo '{{\"items\": []}}'; fi"
        )
    }

    fn stub(&self, name: &str, body: &str) {
        let text = format!("#!/bin/sh\necho {name} >> calls\n{body}\n");
        exec_stub::write_executable(&self.bin.join(name), text).expect("stub");
    }

    fn put(&self, rel: &str, text: &str) {
        std::fs::write(self.root.join(rel), text).expect("file");
    }

    /// Writes `rel` with an mtime `age` seconds before [`NOW`].
    fn aged(&self, rel: &str, text: &str, age: u64) {
        self.put(rel, text);
        let when = SystemTime::UNIX_EPOCH + Duration::from_secs(NOW - age);
        std::fs::File::open(self.root.join(rel))
            .and_then(|f| f.set_modified(when))
            .expect("mtime");
    }

    fn calls(&self) -> String {
        std::fs::read_to_string(self.root.join("calls")).unwrap_or_default()
    }

    fn run_with(&self, args: &[&str], env: &[(&str, &Path)], http: SocketAddr) -> Outcome {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let get = |k: &str| {
            env.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| v.to_string_lossy().into_owned())
        };
        let prog = |name: &str| self.bin.join(name).to_string_lossy().into_owned();
        run(
            &args,
            &Options {
                checkout: &self.root,
                env: &get,
                clock: &FakeClock::new(NOW as f64),
                commands: Commands {
                    datg: vec![prog("datg")],
                    dashboard_db: vec![prog("db")],
                    sync: vec![prog("sync")],
                    python: prog("python"),
                    ps: vec![prog("ps")],
                },
                http,
                limits: self.limits,
                prefix: "zq-",
            },
        )
    }

    /// The lines of `--only <name>`.
    fn only(&self, name: &str) -> String {
        self.run_with(&["--only", name], &[], closed_port()).stdout
    }

    /// The lines of the canary with this checkout as its root.
    fn canary(&self) -> String {
        let root = self.root.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*root];
        self.run_with(&args, &[], closed_port()).stdout
    }
}

const OK: &str = "runtime_selftest: 10 checks ok\n";

/// An address nothing listens on.
fn closed_port() -> SocketAddr {
    let l = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    l.local_addr().expect("addr")
}

/// A server that sends `reply` to every request; `None` never answers.
fn server(reply: Option<&'static str>) -> SocketAddr {
    let l = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = l.local_addr().expect("addr");
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut conn in l.incoming().flatten() {
            let mut buf = [0_u8; 4096];
            let _ = conn.read(&mut buf);
            match reply {
                Some(r) => {
                    let _ = conn.write_all(r.as_bytes());
                }
                None => held.push(conn),
            }
        }
    });
    addr
}

#[test]
fn the_canary_passes_a_whole_round_trip_and_deletes_its_item() {
    let w = World::new();
    assert_eq!(w.canary(), OK);
    assert_eq!(
        w.calls(),
        "python\ndatg\nsync\ndb\npython\nsync\ndb\ndb\n",
        "apply, show, sync, list, close, sync, list, delete"
    );
}

// Criterion 4: no default run reaches a store.
#[test]
fn the_canary_writes_nothing_without_a_named_root() {
    let w = World::new();
    let line = "canary: not run: no --canary-root names the stores it may write\n";
    let out = w.run_with(&["--only", "canary"], &[], closed_port());
    assert_eq!((out.stdout.as_str(), out.code), (line, 1));
    assert_eq!(w.calls(), "", "no child was started");
    // A full run refuses it too; only the reading checks start children, and
    // the one sync among them is a dry run, which writes nothing.
    w.stub(
        "sync",
        "echo \"$*\" >> sync-args; echo 'would_create=0 would_close=0'",
    );
    let out = w.run_with(&["--no-state"], &[], closed_port());
    assert!(out.stdout.starts_with(line), "{}", out.stdout);
    assert_eq!(out.code, 1);
    assert!(!w.root.join("applied").exists(), "nothing was applied");
    let syncs = std::fs::read_to_string(w.root.join("sync-args")).expect("the sync ran");
    let syncs: Vec<&str> = syncs.lines().collect();
    assert!(
        syncs.len() == 1 && syncs[0].ends_with(" --dry-run"),
        "{syncs:?}"
    );
}

#[test]
fn the_canary_refuses_a_store_outside_the_named_root() {
    let other = tempfile::tempdir().expect("tmp");
    let elsewhere = other.path();
    let refused = |w: &World, root: &Path, env: &[(&str, &Path)]| {
        let root = root.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*root];
        let out = w.run_with(&args, env, closed_port());
        assert_eq!(out.code, 1);
        assert_eq!(w.calls(), "", "no child was started");
        out.stdout
    };
    let il = "canary: not run: the IL store is outside --canary-root\n";
    let dash = "canary: not run: the dashboard store is outside --canary-root\n";
    let w = World::new();
    assert_eq!(refused(&w, elsewhere, &[]), il);
    assert_eq!(
        refused(&w, &w.root.join("none"), &[]),
        "canary: not run: the --canary-root directory does not exist\n"
    );
    assert_eq!(refused(&w, &w.root, &[("DASHBOARD_ROOT", elsewhere)]), dash);
    // datg obeys this variable over its project.
    assert_eq!(refused(&w, &w.root, &[("DATG_STATE_DIR", elsewhere)]), il);
    // The script and the system read `..` after a symlink differently.
    for dots in ["none/../../x", "local/../local/owner-queue"] {
        let dots = w.root.join(dots);
        assert_eq!(
            refused(&w, &w.root, &[("DASHBOARD_ROOT", dots.as_path())]),
            dash
        );
    }
    // A child runs in the checkout: a relative value counts from there.
    let up = Path::new("../elsewhere");
    assert_eq!(refused(&w, &w.root, &[("DATG_STATE_DIR", up)]), il);
    // The store itself is inside, and a directory in it leads out.
    let items = w.root.join("local/owner-queue/items");
    std::os::unix::fs::symlink(elsewhere, &items).expect("link");
    assert_eq!(refused(&w, &w.root, &[]), dash);
    std::fs::remove_file(&items).expect("unlink");
    // A link cycle inside the root ends the walk and is no refusal of its own.
    std::os::unix::fs::symlink(w.root.join("local"), &items).expect("link");
    assert_eq!(w.canary(), OK);
    let w = World::new();
    // Symlinked stores resolve to where they point; a dangling link nowhere.
    let il_dir = w.root.join("local/il");
    for target in [elsewhere.to_path_buf(), elsewhere.join("gone")] {
        let _ = std::fs::remove_dir(&il_dir);
        let _ = std::fs::remove_file(&il_dir);
        std::os::unix::fs::symlink(&target, &il_dir).expect("link");
        assert_eq!(refused(&w, &w.root, &[]), il, "{}", target.display());
    }
}

// One refusal per file a child writes beside the two stores.
#[test]
fn the_canary_refuses_each_side_file_outside_the_named_root() {
    let other = tempfile::tempdir().expect("tmp");
    let elsewhere = other.path();
    let refused = |w: &World, env: &[(&str, &Path)], name: &str| {
        let root = w.root.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*root];
        let out = w.run_with(&args, env, closed_port());
        let line = format!("canary: not run: the {name} is outside --canary-root\n");
        assert_eq!((out.stdout, out.code), (line, 1), "{env:?}");
        assert_eq!(w.calls(), "", "no child was started");
    };
    let w = World::new();
    // The prune log lies beside the store: naming the store itself is too little.
    let prune = "dashboard prune log";
    refused(&w, &[("DASHBOARD_ROOT", w.root.as_path())], prune);
    let file = elsewhere.join("x.jsonl");
    let apply = "ilio apply record";
    refused(&w, &[("ILIO_DIR", elsewhere)], apply);
    refused(&w, &[("ILIO_DIR", Path::new("../x"))], apply);
    refused(&w, &[("IL_SYNC_LOG", file.as_path())], "sync overwrite log");
    // At their default places, by symlink; the target need not exist.
    for (rel, name) in [
        ("local/owner-queue-archive", prune),
        ("local/owner-queue-archive/pruned.jsonl", prune),
        ("local/ilio", apply),
        ("local/ilio/last-apply.json", apply),
        ("local/cache/il-sync-overwrites.jsonl", "sync overwrite log"),
        ("local/cache/task-reconcile-push.json", "token push state"),
        (
            "local/cache/task-reconcile-push.json.tmp",
            "token push state",
        ),
        ("local/cache/tasks.db", "tasks database"),
    ] {
        for target in [elsewhere.to_path_buf(), elsewhere.join("gone")] {
            let w = World::new();
            let at = w.root.join(rel);
            std::fs::create_dir_all(at.parent().expect("parent")).expect("dirs");
            std::os::unix::fs::symlink(&target, &at).expect("link");
            refused(&w, &[], name);
        }
    }
}

#[test]
fn the_canary_children_get_a_confined_environment() {
    let w = World::new();
    let vars = "$TMPDIR|$DATG_CMD|$DASHBOARD_DB_CMD|$QUESTIONS_RC_KICK|$PYTHONDONTWRITEBYTECODE";
    w.stub(
        "sync",
        &format!("[ -d \"$TMPDIR\" ] && echo x > \"$TMPDIR/f\"\necho \"{vars}\" >> seen"),
    );
    assert_eq!(w.canary(), OK);
    let seen = std::fs::read_to_string(w.root.join("seen")).expect("seen");
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(lines.len(), 2, "{seen}");
    for line in lines {
        let (tmp, rest) = line.split_once('|').expect("fields");
        assert!(Path::new(tmp).starts_with(&w.root), "{tmp}");
        assert!(!Path::new(tmp).exists(), "the scratch directory is removed");
        let (datg, db) = (w.bin.join("datg"), w.bin.join("db"));
        let want = format!("{}|{}|off|1", datg.display(), db.display());
        assert_eq!(rest, want);
    }
    // The other checks' children keep the caller's environment.
    let w = World::new();
    w.stub(
        "sync",
        "echo \"$QUESTIONS_RC_KICK\" > kick; echo 'would_create=0 would_close=0'",
    );
    let root = w.root.to_string_lossy();
    let args = ["--only", "canary,sync", "--canary-root", &*root];
    assert_eq!(w.run_with(&args, &[], closed_port()).stdout, OK);
    let kick = std::fs::read_to_string(w.root.join("kick")).expect("kick");
    let own = std::env::var("QUESTIONS_RC_KICK").unwrap_or_default();
    assert_eq!(kick.trim_end(), own);
}

// The sync child's own lock is in its scratch directory.
#[test]
fn the_canary_sync_waits_for_the_live_sync_lock() {
    let mut w = World::new();
    let tmp = tempfile::tempdir().expect("tmp");
    let store = w.root.join("local/owner-queue");
    let env = |k: &str| (k == "TMPDIR").then(|| tmp.path().to_string_lossy().into_owned());
    let canary = |w: &World| {
        let root = w.root.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*root];
        w.run_with(&args, &[("TMPDIR", tmp.path())], closed_port())
    };
    assert_eq!(canary(&w).stdout, OK);
    let made = std::fs::read_dir(tmp.path()).expect("tmp").count();
    assert_eq!(made, 0, "the lock file is never made");

    w.limits.child = Duration::from_secs(3);
    let held = ilsync::acquire(&store.to_string_lossy(), w.limits.child, &env);
    assert!(matches!(held, Ok(Some(_))), "the live lock");
    let _ = std::fs::remove_file(w.root.join("calls"));
    canary(&w);
    assert!(!w.calls().contains("sync"), "{}", w.calls());
    drop(held);
    let _ = std::fs::remove_file(w.root.join("calls"));
    canary(&w);
    assert!(w.calls().contains("sync"), "{}", w.calls());
}

#[test]
fn the_canary_item_is_deleted_on_every_path() {
    // The item is made and the round trip ends before it has seen it.
    for (name, body) in [
        ("datg", "echo oops"),
        ("sync", "exec sleep 30"),
        ("python", "touch applied; exit 3"),
    ] {
        let mut w = World::new();
        w.limits.child = Duration::from_secs(3);
        w.stub(name, body);
        w.stub("db", &format!("echo \"$*\" >> db-args\n{}", w.db_stub()));
        let out = w.canary();
        assert!(out.starts_with("canary: "), "{name}: {out}");
        assert!(!out.contains("deleted"), "{name}: {out}");
        let args = std::fs::read_to_string(w.root.join("db-args")).expect("args");
        let last = args.lines().last();
        let want = Some("--actor selftest delete items D01");
        assert_eq!(last, want, "{name}");
    }
}

#[test]
fn a_failed_canary_delete_is_a_failure_line() {
    let refuse = "case \"$1\" in --actor) echo 'dashboard-db: refused' >&2; exit 2;; esac\n";
    let left = "dashboard item D01 was not deleted: dashboard-db: refused\n";
    let w = World::new();
    w.stub("db", &format!("{refuse}{}", w.db_stub()));
    assert_eq!(w.canary(), format!("canary: {left}"));
    // It joins the line of a round trip that failed too.
    let w = World::new();
    w.stub("db", &format!("{refuse}{}", w.db_stub()));
    w.stub("python", "touch applied");
    let line = "canary: dashboard item D01 did not go done after the IL close + sync";
    assert_eq!(w.canary(), format!("{line}; {left}"));
    // A delete that cannot run raises, as in the script: the program goes
    // after the last list.
    let w = World::new();
    w.stub(
        "db",
        &format!("[ -f closed ] && rm \"$0\"\n{}", w.db_stub()),
    );
    let db = w.bin.join("db");
    assert_eq!(
        w.canary(),
        format!(
            "canary: check crashed: FileNotFoundError: [Errno 2] No such file or directory: '{}'\n",
            db.display()
        )
    );
    // The dashboard cannot be searched for an item the round trip never saw.
    let w = World::new();
    w.stub("python", "exit 3");
    w.stub("db", "echo 'dashboard-db: locked' >&2; exit 1");
    assert_eq!(
        w.canary(),
        "canary: RuntimeError: the il block apply exited 3; the dashboard was not searched for \
         the canary item: RuntimeError: dashboard-db list: dashboard-db: locked\n"
    );
}

#[test]
fn the_canary_reports_each_broken_step() {
    let w = World::new();
    w.stub("datg", "echo '{\"items\": []}'");
    assert_eq!(
        w.canary(),
        "canary: the applied il block created no IL item\n"
    );

    let w = World::new();
    w.stub("db", "echo '[]'");
    assert_eq!(
        w.canary(),
        "canary: no open dashboard D item for zq-D05 after apply + sync\n"
    );

    // The close never reaches the dashboard: the item is still deleted.
    let w = World::new();
    w.stub("python", "touch applied");
    assert_eq!(
        w.canary(),
        "canary: dashboard item D01 did not go done after the IL close + sync\n"
    );
    assert!(w.calls().ends_with("db\ndb\n"), "{}", w.calls());

    let w = World::new();
    w.stub(
        "python",
        "printf '\\000ValueError\\000goal unknown'; exit 1",
    );
    assert_eq!(w.canary(), "canary: ValueError: goal unknown\n");

    let w = World::new();
    w.stub("python", "exit 3");
    assert_eq!(
        w.canary(),
        "canary: RuntimeError: the il block apply exited 3\n"
    );
}

#[test]
fn a_child_that_hangs_is_missing_or_prints_no_json_fails_its_check() {
    let mut w = World::new();
    w.limits.child = Duration::from_secs(1);
    w.stub("datg", "exec sleep 30");
    let hung = w.canary();
    assert!(
        hung.starts_with("canary: TimeoutExpired: Command '['")
            && hung.ends_with("timed out after 1 seconds\n"),
        "{hung}"
    );
    w.stub("sync", "exec sleep 30");
    let hung = w.only("sync");
    assert!(
        hung.starts_with("sync: check crashed: TimeoutExpired: "),
        "{hung}"
    );
    w.stub("ps", "exec sleep 30");
    let hung = w.only("poller");
    assert!(
        hung.starts_with("poller: check crashed: TimeoutExpired: "),
        "{hung}"
    );

    let w = World::new();
    w.stub("datg", "echo oops");
    let decode = "JSONDecodeError: Expecting value: line 1 column 1 (char 0)";
    assert_eq!(w.canary(), format!("canary: {decode}\n"));
    assert_eq!(w.only("inbox"), format!("inbox: twin check {decode}\n"));
    w.stub("datg", "echo 'datg: broken' >&2; exit 2");
    assert_eq!(
        w.only("inbox"),
        "inbox: twin check RuntimeError: datg show: datg: broken\n"
    );
    w.stub("datg", "echo '{\"items\": []}'");
    w.stub("db", "echo 'dashboard-db: locked' >&2; exit 1");
    assert_eq!(
        w.only("inbox"),
        "inbox: twin check RuntimeError: dashboard-db list: dashboard-db: locked\n"
    );

    let w = World::new();
    for name in ["python", "sync", "ps"] {
        std::fs::remove_file(w.bin.join(name)).expect("stub");
    }
    let missing = |name: &str| {
        let p = w.bin.join(name);
        format!(
            "FileNotFoundError: [Errno 2] No such file or directory: '{}'\n",
            p.display()
        )
    };
    assert_eq!(w.canary(), format!("canary: {}", missing("python")));
    for (check, prog) in [
        ("sync", "sync"),
        ("poller", "ps"),
        ("ledger_spec", "python"),
    ] {
        let want = format!("{check}: check crashed: {}", missing(prog));
        assert_eq!(w.only(check), want);
    }
}

/// Whether `pid` has stopped running. A zombie counts as stopped: a killed
/// orphan stays a zombie under a PID 1 that does not reap.
#[cfg(target_os = "linux")]
fn stopped(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return true;
    };
    // The state is the first field after the parenthesised command name.
    let state = stat.rsplit_once(')').map_or("", |(_, rest)| rest.trim());
    state.starts_with('Z') || state.starts_with('X')
}

/// Whether `pid` has stopped running; launchd reaps orphans on macOS.
#[cfg(not(target_os = "linux"))]
fn stopped(pid: i32) -> bool {
    // SAFETY: signal 0 only probes whether the pid exists.
    unsafe { libc::kill(pid, 0) != 0 }
}

#[test]
fn a_grandchild_that_holds_the_pipe_is_killed_and_does_not_block() {
    // The child ends at once, or hangs too; both leave a process on its pipes.
    for (end, want) in [
        ("echo 'would_create=0 would_close=0'", OK),
        ("exec sleep 30", "sync: check crashed: TimeoutExpired: "),
    ] {
        let mut w = World::new();
        w.limits.child = Duration::from_secs(3);
        w.stub("sync", &format!("sleep 30 &\necho $! > gc\n{end}"));
        let start = Instant::now();
        let out = w.only("sync");
        let took = start.elapsed();
        assert!(took < Duration::from_secs(10), "bounded, took {took:?}");
        assert!(out.starts_with(want), "{out}");
        let pid = std::fs::read_to_string(w.root.join("gc")).expect("pid");
        let pid: i32 = pid.trim().parse().expect("a pid");
        let deadline = Instant::now() + Duration::from_secs(3);
        while !stopped(pid) {
            assert!(Instant::now() < deadline, "grandchild {pid} still runs");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn sync_reports_a_failed_run_and_planned_work() {
    let w = World::new();
    assert_eq!(w.only("sync"), OK);
    w.stub("sync", "echo 'RuntimeError: datg show failed' >&2; exit 1");
    assert_eq!(
        w.only("sync"),
        "sync: dry-run failed: RuntimeError: datg show failed\n"
    );
    w.stub("sync", "echo 'would_create=1 would_close=0'; exit 0");
    assert_eq!(
        w.only("sync"),
        "sync: second run is not a no-op: would_create=1 would_close=0\n"
    );
    w.stub("sync", "");
    assert_eq!(w.only("sync"), "sync: second run is not a no-op: \n");
}

#[test]
fn http_names_each_failure_as_urllib_does() {
    let mut w = World::new();
    w.limits.http = Duration::from_millis(500);
    let http = |addr| w.run_with(&["--only", "http"], &[], addr).stdout;
    assert_eq!(
        http(server(Some("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"))),
        OK
    );
    for (addr, word) in [
        (closed_port(), "URLError"),
        (server(None), "TimeoutError"),
        (server(Some("")), "RemoteDisconnected"),
        (server(Some("nonsense\r\n\r\n")), "BadStatusLine"),
        (server(Some("HTTP/1.1 500 Oops\r\n\r\n")), "HTTPError"),
        (server(Some("HTTP/1.1 204 No Content\r\n\r\n")), "204"),
        // Not followed, so a redirect is a failure (a stated difference).
        (
            server(Some("HTTP/1.1 302 Found\r\nLocation: /x\r\n\r\n")),
            "302",
        ),
    ] {
        assert_eq!(
            http(addr),
            format!("http: / {word}, /api/chat/threads {word}\n")
        );
    }
}

#[test]
fn the_database_hooks_and_factory_checks_name_a_missing_or_bad_file() {
    let w = World::new();
    assert_eq!(
        w.only("tasks_db,events,hooks,factory"),
        "tasks_db: unable to open database file\n\
         hooks: not installed/executable: commit-msg, post-commit\n\
         factory: inbox/factory-check.json missing (the poller's factory check never ran)\n\
         events: tasks.db events table unreadable: tasks.db missing\n"
    );
    w.put("local/cache/tasks.db", &"not a database file\n".repeat(60));
    assert_eq!(
        w.only("tasks_db,events"),
        "tasks_db: file is not a database\n\
         events: tasks.db events table unreadable: file is not a database\n"
    );
    w.aged("inbox/factory-check.json", "{half", 30);
    assert_eq!(
        w.only("factory"),
        "factory: factory-check.json unreadable\n"
    );
    w.aged("inbox/factory-check.json", "{\"overdue\": [1]}", 30);
    assert_eq!(
        w.only("factory"),
        "factory: check crashed: TypeError: sequence item 0: expected str instance, int found\n"
    );
}

// SQLite keeps a text or a blob in any column; the script's subtraction raises.
#[test]
fn a_message_time_that_is_no_number_fails_the_tasks_db_check() {
    for (value, kind) in [("'soon'", "str"), ("'12'", "str"), ("x'01'", "bytes")] {
        let w = World::new();
        let made = Command::new("sqlite3")
            .arg(w.root.join("local/cache/tasks.db"))
            .arg(format!(
                "create table msgs (ts); insert into msgs values ({value});"
            ))
            .status()
            .expect("sqlite3 runs");
        assert!(made.success());
        assert_eq!(
            w.only("tasks_db"),
            format!(
                "tasks_db: check crashed: TypeError: unsupported operand type(s) for -: 'float' and '{kind}'\n"
            )
        );
    }
}

#[test]
fn the_ledger_guards_are_bounded_and_their_failures_named() {
    let mut w = World::new();
    w.stub("python", "echo 'L-1 ok'");
    assert_eq!(w.only("ledger_spec"), OK);
    w.stub("python", "echo 'L-1 ok'; echo 'L-2 FAIL: x: y'; exit 1");
    assert_eq!(w.only("ledger_spec"), "ledger_spec: L-2 FAIL\n");
    w.stub("python", "exit 1");
    assert_eq!(w.only("ledger_spec"), "ledger_spec: check failed\n");
    w.limits.guards = Duration::from_secs(1);
    w.stub("python", "exec sleep 30");
    assert_eq!(
        w.only("ledger_spec"),
        "ledger_spec: guards did not finish in 1 s\n"
    );
}

#[test]
fn the_python_poller_rule_holds_with_no_marker_or_a_shadow_marker() {
    let w = World::new();
    let line = "python3 scripts/fleet-poll.py --interval 60";
    w.stub("ps", &format!("echo '{line}'"));
    for marker in [None, Some(r#"{"mode":"shadow","at":"x"}"#)] {
        if let Some(m) = marker {
            w.put("local/meta/cutover.json", m);
        }
        w.aged("inbox/poll-state.json", "{}", 60);
        assert_eq!(w.only("poller"), OK);
        w.aged("inbox/poll-state.json", "{}", 121);
        assert_eq!(
            w.only("poller"),
            "poller: last cycle 121s ago, over 2x the 60s interval\n"
        );
    }
}

/// A live marker, a registry polling every 60 s (120 s bound), a beat and a
/// cycle `age` seconds old.
fn rust_poller(w: &World, beat: u64, age: u64) {
    w.put("local/meta/cutover.json", r#"{"mode":"live","at":"x"}"#);
    w.put(
        "local/meta/registry.json",
        r#"{"version":1,"poll":{"every_s":60,"timeout_s":120},"jobs":[{"id":"sample-job","title":"t","owner":"architect","kind":"script","enabled":true,"script":{"argv":["x"]},"schedule":{"every":"1m"}}]}"#,
    );
    let unix = NOW - beat;
    w.put(
        "local/meta/sched.alive",
        &format!(r#"{{"pid":1,"ts":"x","unix":{unix},"config_sha":"x","jobs":1,"mode":"live"}}"#),
    );
    w.aged("inbox/poll-state.json", "{}", age);
    w.stub(
        "ps",
        "echo '/opt/example/bin/trusty-architect-sched daemon --root /opt/example'",
    );
}

#[test]
fn a_live_marker_checks_the_rust_poller() {
    let w = World::new();
    rust_poller(&w, 30, 60);
    assert_eq!(w.only("poller"), OK, "healthy");
    rust_poller(&w, 121, 60);
    assert_eq!(
        w.only("poller"),
        "poller: the scheduler's last beat was 121s ago, over 120s\n"
    );
    rust_poller(&w, 30, 241);
    assert_eq!(
        w.only("poller"),
        "poller: last cycle 241s ago, over 240s (2x the 60s interval and one 120s cycle)\n"
    );
    // The Python poller, a one-shot verb and a grep are not the daemon.
    w.stub(
        "ps",
        "echo 'python3 scripts/fleet-poll.py --interval 60'\n\
         echo '/opt/example/bin/trusty-architect-sched status'\n\
         echo 'grep trusty-architect-sched daemon'",
    );
    assert_eq!(
        w.only("poller"),
        "poller: no trusty-architect-sched daemon process\n"
    );
    rust_poller(&w, 30, 60);
    std::fs::remove_file(w.root.join("inbox/poll-state.json")).expect("state");
    assert_eq!(
        w.only("poller"),
        "poller: poll-state.json unreadable (FileNotFoundError)\n"
    );
    std::fs::remove_file(w.root.join("local/meta/sched.alive")).expect("alive");
    assert_eq!(
        w.only("poller"),
        "poller: sched.alive missing or unreadable\n"
    );
    rust_poller(&w, 30, 60);
    w.put("local/meta/registry.json", "{");
    let out = w.only("poller");
    assert!(
        out.starts_with("poller: registry.json unreadable: "),
        "{out}"
    );
}

#[test]
fn a_heartbeat_from_the_future_or_from_shadow_mode_is_a_failure() {
    let w = World::new();
    rust_poller(&w, 0, 60);
    let alive = |unix: u64, mode: &str| {
        w.put(
            "local/meta/sched.alive",
            &format!(
                r#"{{"pid":1,"ts":"x","unix":{unix},"config_sha":"x","jobs":1,"mode":"{mode}"}}"#
            ),
        );
        w.only("poller")
    };
    assert_eq!(alive(NOW, "live"), OK);
    assert_eq!(
        alive(NOW + 90, "live"),
        "poller: the scheduler's last beat is 90s in the future\n"
    );
    assert_eq!(
        alive(NOW, "shadow"),
        "poller: the scheduler runs in \"shadow\" mode, and the cutover marker says live\n"
    );
}

#[test]
fn a_disabled_poll_job_is_a_failure_line() {
    let w = World::new();
    rust_poller(&w, 30, 60);
    let path = w.root.join("local/meta/registry.json");
    let text = std::fs::read_to_string(&path).expect("registry");
    let off = text.replacen(r#""poll":{"#, r#""poll":{"enabled":false,"#, 1);
    assert_ne!(off, text);
    w.put("local/meta/registry.json", &off);
    assert_eq!(
        w.only("poller"),
        "poller: the poll job is disabled in registry.json\n"
    );
}

#[test]
fn an_unreadable_cutover_marker_is_a_failure_line() {
    let w = World::new();
    rust_poller(&w, 30, 60);
    for bad in ["", "{", r#"{"mode":"python","at":"x"}"#] {
        w.put("local/meta/cutover.json", bad);
        let out = w.only("poller");
        assert!(
            out.starts_with("poller: cutover marker unreadable: "),
            "{bad:?}: {out}"
        );
    }
}

#[test]
fn only_and_no_state_write_no_state_file() {
    let w = World::new();
    let state = w.root.join("inbox/selftest-state.json");
    for args in [&["--only", "hooks"][..], &["--no-state"]] {
        assert_eq!(w.run_with(args, &[], closed_port()).code, 1);
        assert!(!state.exists(), "{args:?}");
    }
    assert_eq!(w.run_with(&["--bogus"], &[], closed_port()).code, 2);
    assert!(!state.exists());
}

#[test]
fn the_state_file_is_replaced_whole_and_a_failed_write_exits_1() {
    let w = World::new();
    w.put("inbox/selftest-state.json", "old");
    let out = w.run_with(&[], &[], closed_port());
    assert_eq!((out.code, out.stderr.as_str()), (1, ""));
    let text = std::fs::read_to_string(w.root.join("inbox/selftest-state.json")).expect("state");
    let doc: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(doc["ts"], serde_json::json!(NOW as f64));
    let names: Vec<&str> = doc["failures"]
        .as_array()
        .expect("failures")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert_eq!(
        names,
        [
            "canary", "events", "factory", "hooks", "http", "poller", "tasks_db"
        ]
    );
    let lines: Vec<&str> = doc["lines"]
        .as_array()
        .expect("lines")
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert_eq!(lines.join("\n") + "\n", out.stdout);
    assert!(!w.root.join("inbox/selftest-state.json.tmp").exists());

    let file = w.root.join("a-file");
    w.put("a-file", "x");
    let out = w.run_with(
        &[],
        &[("SUPERVISOR_INBOX_DIR", file.as_path())],
        closed_port(),
    );
    assert_eq!(out.code, 1);
    assert_eq!(
        out.stderr,
        format!(
            "FileExistsError: [Errno 17] File exists: '{}'\n",
            file.display()
        )
    );
}
