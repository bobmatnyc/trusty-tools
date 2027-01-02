//! #12087: every failure arm of the runtime selftest, and the two rules the
//! recordings cannot show: the canary's named root and the live Rust poller.
//! #13850: the canary's root is a directory beside the checkout; its stores
//! lie under it, never in the checkout.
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

/// A temp checkout, the canary's root beside it, and the stub programs.
struct World {
    _dir: tempfile::TempDir,
    root: PathBuf,
    canary: PathBuf,
    bin: PathBuf,
    limits: Limits,
}

impl World {
    /// Stubs on which the canary's round trip passes: the first apply (`new:`)
    /// makes both items, the second (`close:`) marks them done.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tmp");
        let root = dir.path().canonicalize().expect("real path");
        let (bin, canary, root) = (root.join("bin"), root.join("canary"), root.join("co"));
        std::fs::create_dir_all(canary.join("local")).expect("canary root");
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
            canary,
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

    /// The lines of the canary with [`World::canary`] as its root.
    fn canary(&self) -> String {
        self.canary_with(&[]).stdout
    }

    /// The canary run with `env`.
    fn canary_with(&self, env: &[(&str, &Path)]) -> Outcome {
        let root = self.canary.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*root];
        self.run_with(&args, env, closed_port())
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
    let refused = |w: &World, root: &Path| {
        let root = root.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*root];
        let out = w.run_with(&args, &[], closed_port());
        assert_eq!(out.code, 1);
        assert_eq!(w.calls(), "", "no child was started");
        out.stdout
    };
    let il = "canary: not run: the IL store is outside --canary-root\n";
    let dash = "canary: not run: the dashboard store is outside --canary-root\n";
    let w = World::new();
    assert_eq!(
        refused(&w, &w.canary.join("none")),
        "canary: not run: the --canary-root directory does not exist\n"
    );
    // The store itself is inside, and a directory in it leads out.
    let items = w.canary.join("local/owner-queue/items");
    std::fs::create_dir_all(items.parent().expect("parent")).expect("dirs");
    std::os::unix::fs::symlink(elsewhere, &items).expect("link");
    assert_eq!(refused(&w, &w.canary), dash);
    std::fs::remove_file(&items).expect("unlink");
    // A link cycle inside the root ends the walk and is no refusal of its own.
    std::os::unix::fs::symlink(w.canary.join("local"), &items).expect("link");
    assert_eq!(w.canary(), OK);
    let w = World::new();
    // Symlinked stores resolve to where they point; a dangling link nowhere.
    let il_dir = w.canary.join("local/il");
    for target in [elsewhere.to_path_buf(), elsewhere.join("gone")] {
        let _ = std::fs::remove_dir(&il_dir);
        let _ = std::fs::remove_file(&il_dir);
        std::os::unix::fs::symlink(&target, &il_dir).expect("link");
        assert_eq!(refused(&w, &w.canary), il, "{}", target.display());
    }
}

// One refusal per file a child writes beside the two stores.
#[test]
fn the_canary_refuses_each_side_file_outside_the_named_root() {
    let other = tempfile::tempdir().expect("tmp");
    let elsewhere = other.path();
    let prune = "dashboard prune log";
    let apply = "ilio apply record";
    // At their places in the root, by symlink; the target need not exist.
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
            let at = w.canary.join(rel);
            std::fs::create_dir_all(at.parent().expect("parent")).expect("dirs");
            std::os::unix::fs::symlink(&target, &at).expect("link");
            let out = w.canary_with(&[]);
            let line = format!("canary: not run: the {name} is outside --canary-root\n");
            assert_eq!((out.stdout, out.code), (line, 1), "{rel}");
            assert_eq!(w.calls(), "", "no child was started");
        }
    }
}

/// Every file under `dir`, with its bytes and mtime.
fn tree(dir: &Path) -> Vec<(PathBuf, Vec<u8>, SystemTime)> {
    let mut all = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return all;
    };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            all.extend(tree(&path));
        } else {
            let meta = std::fs::metadata(&path).expect("meta");
            let bytes = std::fs::read(&path).expect("bytes");
            all.push((path, bytes, meta.modified().expect("mtime")));
        }
    }
    all.sort();
    all
}

/// #13850 AC5: with a root beside the checkout the canary passes, and every
/// store a child writes lies under the root: the ledger, the dashboard
/// store, the apply record, the sync log and the token push state beside the
/// `tasks.db` the sync is given. The live stores, the checkout's own and
/// those the caller's variables name, are untouched.
#[test]
fn the_canary_runs_inside_its_root_and_leaves_the_live_stores_alone() {
    let w = World::new();
    w.aged("local/cache/tasks.db", "live tasks", 3600);
    let live = tempfile::tempdir().expect("tmp");
    let vars = [
        "DASHBOARD_ROOT",
        "DATG_STATE_DIR",
        "ILIO_DIR",
        "IL_SYNC_LOG",
    ];
    let named: Vec<PathBuf> = vars.iter().map(|v| live.path().join(v)).collect();
    let env: Vec<(&str, &Path)> = vars
        .iter()
        .copied()
        .zip(named.iter().map(PathBuf::as_path))
        .collect();
    w.stub(
        "python",
        "case \"$*\" in *apply_block*) ;; *) exit 0;; esac\n\
         mkdir -p \"$ILIO_DIR\" \"$DATG_STATE_DIR\" \"$DASHBOARD_ROOT/items\"\n\
         echo x > \"$ILIO_DIR/last-apply.json\"; echo x > \"$DATG_STATE_DIR/state.json\"\n\
         echo x > \"$DASHBOARD_ROOT/items/D01.json\"\n\
         if grep -q '^close:'; then touch closed; else touch applied; fi",
    );
    w.stub(
        "sync",
        "while [ $# -gt 0 ]; do [ \"$1\" = --tasks-db ] && db=$2; shift; done\n\
         echo \"$db\" >> sync-db; mkdir -p \"$(dirname \"$db\")\"\n\
         echo x > \"$(dirname \"$db\")/task-reconcile-push.json\"\n\
         echo x > \"$IL_SYNC_LOG\"; echo 'would_create=0 would_close=0'",
    );
    let before = tree(&w.root.join("local"));
    assert_eq!(w.canary_with(&env).stdout, OK);
    assert_eq!(tree(&w.root.join("local")), before, "the checkout's stores");
    assert_eq!(
        tree(live.path()),
        Vec::new(),
        "the stores the variables name"
    );
    let db = w.canary.join("local/cache/tasks.db");
    let synced = std::fs::read_to_string(w.root.join("sync-db")).expect("sync-db");
    assert_eq!(synced, format!("{}\n{}\n", db.display(), db.display()));
    let written: Vec<PathBuf> = tree(&w.canary).into_iter().map(|(p, ..)| p).collect();
    let want: Vec<PathBuf> = [
        "local/cache/il-sync-overwrites.jsonl",
        "local/cache/task-reconcile-push.json",
        "local/il/.trusty-mpm/datg/state.json",
        "local/ilio/last-apply.json",
        "local/owner-queue/items/D01.json",
    ]
    .iter()
    .map(|r| w.canary.join(r))
    .collect();
    assert_eq!(written, want, "all the canary wrote, and only in its root");
}

/// #13850: a root that is, holds or lies in a live store is refused before
/// any child starts or any file is made; a symlink to one counts as it.
#[test]
fn the_canary_refuses_a_root_that_overlaps_a_live_store() {
    let w = World::new();
    w.aged("local/cache/tasks.db", "live tasks", 3600);
    let other = tempfile::tempdir().expect("tmp");
    let link = other.path().join("link");
    std::os::unix::fs::symlink(w.root.join("local/cache"), &link).expect("link");
    let co = "Architect checkout";
    // The root, the one variable the caller sets, the live store's name.
    type Case<'a> = (PathBuf, Option<(&'a str, PathBuf)>, &'a str);
    let mut cases: Vec<Case<'_>> = vec![
        (w.root.clone(), None, co),
        (w.root.join("local/cache"), None, co),
        (link.clone(), None, co),
        (w.root.parent().expect("parent").to_path_buf(), None, co),
    ];
    for (var, name) in [
        ("DASHBOARD_ROOT", "dashboard store"),
        ("SUPERVISOR_INBOX_DIR", "inbox"),
        ("DATG_STATE_DIR", "IL store"),
        ("ILIO_DIR", "ilio directory"),
        ("IL_SYNC_LOG", "sync overwrite log"),
    ] {
        cases.push((
            w.canary.clone(),
            Some((var, w.canary.join("local/x"))),
            name,
        ));
    }
    let before = tree(&w.root.join("local"));
    for (root, env, name) in cases {
        let env: Vec<(&str, &Path)> = env.iter().map(|(k, v)| (*k, v.as_path())).collect();
        let listed = tree(&root);
        let text = root.to_string_lossy();
        let args = ["--only", "canary", "--canary-root", &*text];
        let out = w.run_with(&args, &env, closed_port());
        let line = format!("canary: not run: --canary-root overlaps the live {name}\n");
        assert_eq!((out.stdout, out.code), (line, 1), "{text} {env:?}");
        assert_eq!(w.calls(), "", "no child was started");
        assert_eq!(tree(&root), listed, "nothing made in {text}");
    }
    assert_eq!(tree(&w.root.join("local")), before, "the live stores");
}

/// The canary run with `env` is refused for overlapping the live `name`,
/// and no child started.
fn refused_overlap(w: &World, env: &[(&str, &Path)], name: &str) {
    let out = w.canary_with(env);
    let line = format!("canary: not run: --canary-root overlaps the live {name}\n");
    assert_eq!((out.stdout, out.code), (line, 1), "{env:?}");
    assert_eq!(w.calls(), "", "no child was started");
}

/// #13850: a live store path with `..` is compared after the script's
/// reading (`..` first) and the system's (symlinks first); a relative value
/// counts from the checkout.
#[test]
fn the_canary_refuses_a_live_store_path_that_climbs_into_the_root() {
    let w = World::new();
    let base = w.root.parent().expect("parent");
    // `fwd/..` is the canary's parent to the system, the checkout's to the script.
    std::os::unix::fs::symlink(w.canary.join("local"), base.join("fwd")).expect("link");
    std::os::unix::fs::symlink(w.root.join("local"), base.join("back")).expect("link");
    let dash = "dashboard store";
    for dots in [
        "gone/../canary/local/owner-queue",
        "co/../canary/local/owner-queue",
        "back/../canary/local/x",
        "fwd/../x",
    ] {
        refused_overlap(&w, &[("DASHBOARD_ROOT", &base.join(dots))], dash);
    }
    let up = Path::new("../canary/x");
    refused_overlap(&w, &[("DATG_STATE_DIR", up)], "IL store");
    let up = Path::new("../canary/local/ilio");
    refused_overlap(&w, &[("ILIO_DIR", up)], "ilio directory");
}

/// #13850: a live store whose real path cannot be found may be the root.
#[test]
fn the_canary_refuses_a_live_store_it_cannot_resolve() {
    let w = World::new();
    let link = w.root.parent().expect("parent").join("dangling");
    std::os::unix::fs::symlink(w.root.join("gone"), &link).expect("link");
    for at in [link.clone(), link.join("x")] {
        refused_overlap(&w, &[("DASHBOARD_ROOT", &at)], "dashboard store");
    }
}

/// #13850: a checkout store linked out of the checkout and into the root.
#[test]
fn the_canary_refuses_a_checkout_store_linked_into_the_root() {
    let elsewhere = tempfile::tempdir().expect("tmp");
    for (rel, name) in [
        ("local/il", "IL store"),
        ("local/cache", "tasks database"),
        ("local/ilio", "ilio directory"),
        ("local/owner-queue", "dashboard store"),
    ] {
        let w = World::new();
        let at = w.root.join(rel);
        let _ = std::fs::remove_dir(&at);
        std::os::unix::fs::symlink(&w.canary, &at).expect("link");
        // The env-named dashboard store is elsewhere; the checkout's is linked.
        refused_overlap(&w, &[("DASHBOARD_ROOT", elsewhere.path())], name);
    }
}

#[test]
fn the_canary_children_get_a_confined_environment() {
    let w = World::new();
    let vars = "$TMPDIR|$DATG_STATE_DIR|$ILIO_DIR|$IL_SYNC_LOG|$DATG_CMD|$DASHBOARD_DB_CMD|$QUESTIONS_RC_KICK|$PYTHONDONTWRITEBYTECODE";
    w.stub(
        "sync",
        &format!("[ -d \"$TMPDIR\" ] && echo x > \"$TMPDIR/f\"\necho \"{vars}\" >> seen"),
    );
    assert_eq!(w.canary(), OK);
    let seen = std::fs::read_to_string(w.root.join("seen")).expect("seen");
    let lines: Vec<&str> = seen.lines().collect();
    assert_eq!(lines.len(), 2, "{seen}");
    let local = w.canary.join("local");
    let ours = format!(
        "{}|{}|{}",
        local.join("il/.trusty-mpm/datg").display(),
        local.join("ilio").display(),
        local.join("cache/il-sync-overwrites.jsonl").display()
    );
    for line in lines {
        let (tmp, rest) = line.split_once('|').expect("fields");
        assert!(Path::new(tmp).starts_with(&w.canary), "{tmp}");
        assert!(!Path::new(tmp).exists(), "the scratch directory is removed");
        let rest = rest.strip_prefix(&ours).expect("the root's stores");
        let rest = rest.strip_prefix('|').expect("fields");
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
    let root = w.canary.to_string_lossy();
    let args = ["--only", "canary,sync", "--canary-root", &*root];
    assert_eq!(w.run_with(&args, &[], closed_port()).stdout, OK);
    let kick = std::fs::read_to_string(w.root.join("kick")).expect("kick");
    let own = std::env::var("QUESTIONS_RC_KICK").unwrap_or_default();
    assert_eq!(kick.trim_end(), own);
}

// The sync child's own lock is in its scratch directory. #13850: the lock is
// the canary store's; the live store's lock does not hold it up.
#[test]
fn the_canary_sync_waits_for_its_store_lock() {
    let mut w = World::new();
    let tmp = tempfile::tempdir().expect("tmp");
    let store = w.canary.join("local/owner-queue");
    let env = |k: &str| (k == "TMPDIR").then(|| tmp.path().to_string_lossy().into_owned());
    let canary = |w: &World| w.canary_with(&[("TMPDIR", tmp.path())]);
    assert_eq!(canary(&w).stdout, OK);
    let made = std::fs::read_dir(tmp.path()).expect("tmp").count();
    assert_eq!(made, 0, "the lock file is never made");

    w.limits.child = Duration::from_secs(3);
    let live = w.root.join("local/owner-queue");
    let held = ilsync::acquire(&live.to_string_lossy(), w.limits.child, &env);
    assert!(matches!(held, Ok(Some(_))), "the live lock");
    let _ = std::fs::remove_file(w.root.join("calls"));
    canary(&w);
    assert!(w.calls().contains("sync"), "{}", w.calls());
    drop(held);
    let held = ilsync::acquire(&store.to_string_lossy(), w.limits.child, &env);
    assert!(matches!(held, Ok(Some(_))), "the canary store's lock");
    let _ = std::fs::remove_file(w.root.join("calls"));
    canary(&w);
    assert!(!w.calls().contains("sync"), "{}", w.calls());
    drop(held);
    let _ = std::fs::remove_file(w.root.join("calls"));
    canary(&w);
    assert!(w.calls().contains("sync"), "{}", w.calls());
}

/// The paths on which the item is made and the round trip ends before it has
/// seen it; `None` removes the program, so its start raises.
// #14595: no path waits for the child limit, so the limit can stay long and
// a short stall of another child cannot reach it.
const ENDED_EARLY: [(&str, Option<&str>); 3] = [
    ("datg", Some("echo oops")),
    ("sync", None),
    ("python", Some("touch applied; exit 3")),
];

#[test]
fn the_canary_item_is_deleted_on_every_path() {
    deleted_on(&ENDED_EARLY, "");
}

/// #14595: the first `dashboard-db` start of each run stalls for 3.5 s, as a
/// busy disk can make it; the item is still deleted.
#[test]
fn a_short_stall_of_dashboard_db_still_deletes_the_canary_item() {
    deleted_on(
        &ENDED_EARLY[..1],
        "[ -f stalled ] || { touch stalled; sleep 3.5; }",
    );
}

/// Runs the canary once per `(stub, body)` path, with `stall` first in the db
/// stub, and checks the last db call deleted the item.
fn deleted_on(paths: &[(&str, Option<&str>)], stall: &str) {
    for &(name, body) in paths {
        let w = World::new();
        match body {
            Some(body) => w.stub(name, body),
            None => std::fs::remove_file(w.bin.join(name)).expect("rm stub"),
        }
        let db = w.db_stub();
        w.stub("db", &format!("{stall}\necho \"$*\" >> db-args\n{db}"));
        let out = w.canary();
        assert!(out.starts_with("canary: "), "{name}: {out}");
        assert!(!out.contains("deleted"), "{name}: {out}");
        // #14595: a db that never wrote its args shows the canary's own line.
        let args = std::fs::read_to_string(w.root.join("db-args"))
            .unwrap_or_else(|e| panic!("{name}: no db-args ({e}); the canary said: {out}"));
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

/// #14595: a process outside the child's group holds a copy of its pipes for
/// 2 s after `ps` ends, as a sibling thread's child does until it execs. The
/// check waits for it and is not reported as crashed.
#[test]
fn a_short_hold_of_the_ps_pipes_outside_the_group_is_not_a_crash() {
    let w = World::new();
    rust_poller(&w, 30, 60);
    // The holder writes `held` only after leaving the group, and the stub
    // waits for that file, so the group kill cannot race the move.
    w.stub(
        "ps",
        "rm -f held\n\
         perl -e 'setpgrp(0,0); open(F, \">\", \"held\"); print F $$; close F; select(undef, undef, undef, 2)' &\n\
         while [ ! -s held ]; do sleep 0.05; done\n\
         echo '/opt/example/bin/trusty-architect-sched daemon --root /opt/example'",
    );
    assert_eq!(w.only("poller"), OK);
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
