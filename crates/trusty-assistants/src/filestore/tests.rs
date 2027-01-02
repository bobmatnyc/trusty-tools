//! The file store's acceptance checks (design section 7) and error arms.
//!
//! Each error arm checks the Fail-Open rule: the error is reported, and the
//! record's state does not advance. The chmod-based "never opened" checks
//! assume a non-root test user.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use super::hash::hex;
use super::scan::{diff, scan_with};
use super::walk::Walk;
use super::*;
use crate::assistants::{ASSISTANTS_DIR_ENV, AssistantHome, AssistantInstanceId};
use crate::runner::log::InstanceLog;

struct Fixture {
    base: tempfile::TempDir,
    store: FileStore,
}

impl Fixture {
    fn root(&self) -> &Path {
        self.store.root()
    }
}

fn fixture() -> Fixture {
    let base = tempfile::tempdir().expect("tempdir");
    let root = base.path().join("store");
    let home = base.path().join("home");
    fs::create_dir(&root).expect("store dir");
    fs::create_dir(&home).expect("home dir");
    let store = FileStore::at("t", &root, &home.join(FILESTORE_DIR)).expect("store");
    Fixture { base, store }
}

fn opts() -> Options {
    Options {
        busy_timeout: Duration::from_millis(100),
        ..Options::default()
    }
}

fn put(root: &Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent");
    }
    fs::write(&path, bytes).expect("write");
}

fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
}

fn sha(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn record(f: &Fixture) -> Record {
    Record::open(f.store.record_dir(), opts().busy_timeout).expect("record")
}

/// Every change, oldest first.
fn changes(f: &Fixture) -> Vec<Change> {
    let mut rows = record(f).recent(usize::MAX).expect("changes");
    rows.reverse();
    rows
}

fn tracked(f: &Fixture) -> BTreeMap<String, FileRow> {
    record(f).tracked().expect("files")
}

fn keys(f: &Fixture) -> Vec<String> {
    tracked(f).into_keys().collect()
}

/// Every file under `dir` with its bytes.
fn tree(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(dir).expect("read_dir") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            out.extend(tree(&path));
        } else {
            out.insert(path.clone(), fs::read(&path).expect("read"));
        }
    }
    out
}

#[test]
fn exclusion_matches_the_design_list() {
    for name in [
        ".git",
        ".venv",
        ".env.local",
        "tokens.json",
        "owner-token",
        "a.sealed",
        "recovery.key",
        "x.sock",
        "register.sqlite3",
        "register.sqlite3-wal",
        ".DS_Store",
        "._notes.md",
        "~$report.docx",
        ".~lock.sheet.ods#",
        ".ta-write-1234",
    ] {
        assert!(is_excluded(name), "{name} must be excluded");
    }
    for name in [
        "notes.md",
        "git",
        ".gitignore",
        "env.local.md",
        "socket.txt",
    ] {
        assert!(!is_excluded(name), "{name} must be tracked");
    }
    assert!(path_excluded("sub/.git/config"));
    assert!(!path_excluded("sub/notes.md"));
}

// Acceptance check 1.
#[test]
fn first_scan_writes_a_baseline_and_a_second_scan_hashes_nothing() {
    let f = fixture();
    put(f.root(), "a.txt", b"alpha");
    put(f.root(), "sub/b.txt", b"beta");

    let first = scan(&f.store, &opts()).expect("first scan");
    assert!(first.baseline);
    assert_eq!((first.tracked, first.hashed, first.changes()), (2, 2, 0));
    let rows = changes(&f);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].kind, ChangeKind::Baseline);
    assert_eq!(rows[0].size, Some(2));
    let files = tracked(&f);
    assert_eq!(keys(&f), ["a.txt", "sub/b.txt"]);
    assert_eq!(files["a.txt"].sha256, sha(b"alpha"));
    assert_eq!(files["a.txt"].size, 5);

    let second = scan(&f.store, &opts()).expect("second scan");
    assert!(!second.baseline);
    assert_eq!((second.hashed, second.changes()), (0, 0));
    assert_eq!(changes(&f).len(), 1);
}

// Acceptance check 2.
#[test]
fn shell_add_modify_delete_and_rename_give_four_outside_rows() {
    let f = fixture();
    put(f.root(), "keep.txt", b"keep");
    put(f.root(), "edit.txt", b"v1");
    put(f.root(), "gone.txt", b"bye");
    put(f.root(), "old.txt", b"moving");
    scan(&f.store, &opts()).expect("baseline");

    fs::copy(f.root().join("keep.txt"), f.root().join("copy.txt")).expect("cp");
    fs::write(f.root().join("edit.txt"), b"version two").expect("edit");
    fs::remove_file(f.root().join("gone.txt")).expect("rm");
    fs::rename(f.root().join("old.txt"), f.root().join("new.txt")).expect("mv");
    let report = scan(&f.store, &opts()).expect("scan");
    assert_eq!(
        (
            report.added,
            report.modified,
            report.deleted,
            report.renamed
        ),
        (1, 1, 1, 1)
    );

    let rows: Vec<Change> = changes(&f).into_iter().skip(1).collect();
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows.iter().all(|c| c.who == Who::Outside));
    let by = |kind: ChangeKind| rows.iter().find(|c| c.kind == kind).expect("row of kind");
    let add = by(ChangeKind::Add);
    assert_eq!(add.path, "copy.txt");
    assert_eq!(
        (add.size, add.sha256.clone()),
        (Some(4), Some(sha(b"keep")))
    );
    let modify = by(ChangeKind::Modify);
    assert_eq!(modify.path, "edit.txt");
    assert_eq!(modify.size, Some(11));
    assert_eq!(modify.sha256, Some(sha(b"version two")));
    assert_eq!(modify.prev_sha256, Some(sha(b"v1")));
    let delete = by(ChangeKind::Delete);
    assert_eq!(delete.path, "gone.txt");
    assert_eq!((delete.size, delete.sha256.clone()), (None, None));
    assert_eq!(delete.prev_sha256, Some(sha(b"bye")));
    let rename = by(ChangeKind::Rename);
    assert_eq!(rename.path, "new.txt");
    assert_eq!(rename.old_path.as_deref(), Some("old.txt"));
    assert_eq!(
        (rename.size, rename.sha256.clone()),
        (Some(6), Some(sha(b"moving")))
    );
    assert_eq!(keys(&f), ["copy.txt", "edit.txt", "keep.txt", "new.txt"]);
}

// Acceptance check 3.
#[test]
fn a_ta_write_gives_one_assistant_row_and_the_next_scan_adds_none() {
    let f = fixture();
    scan(&f.store, &opts()).expect("baseline");

    let first = write_file(&f.store, "notes/a.md", b"hello", &opts()).expect("write");
    assert_eq!(first.kind, Some(ChangeKind::Add));
    assert_eq!(
        fs::read(f.root().join("notes/a.md")).expect("read"),
        b"hello"
    );
    let rows = changes(&f);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[1].kind, rows[1].who),
        (ChangeKind::Add, Who::Assistant)
    );
    assert_eq!(
        (rows[1].size, rows[1].sha256.clone()),
        (Some(5), Some(sha(b"hello")))
    );

    let after = scan(&f.store, &opts()).expect("scan");
    assert_eq!((after.changes(), after.hashed), (0, 0));
    assert_eq!(changes(&f).len(), 2);

    let second = write_file(&f.store, "notes/a.md", b"hello again", &opts()).expect("write");
    assert_eq!(second.kind, Some(ChangeKind::Modify));
    let same = write_file(&f.store, "notes/a.md", b"hello again", &opts()).expect("write");
    assert_eq!(same.kind, None);
    let rows = changes(&f);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].who, Who::Assistant);
    assert_eq!(rows[2].prev_sha256, Some(sha(b"hello")));
    assert_eq!(scan(&f.store, &opts()).expect("scan").changes(), 0);
    assert_eq!(changes(&f).len(), 3);
    // No temp file is left behind.
    assert_eq!(tree(&f.root().join("notes")).len(), 1);
}

// Acceptance check 4.
#[test]
fn excluded_names_are_never_recorded_or_opened() {
    let f = fixture();
    put(f.root(), "plain.txt", b"plain");
    put(f.root(), ".git/config", b"[core]");
    put(f.root(), "sub/.git", b"gitdir: elsewhere");
    let secrets = [
        ".env.local",
        "tokens.json",
        "x.sock",
        "register.sqlite3-wal",
        "sub/.DS_Store",
    ];
    for rel in secrets {
        put(f.root(), rel, b"secret");
        // Opening any of these would fail and be reported as an issue.
        chmod(&f.root().join(rel), 0o000);
    }
    chmod(&f.root().join(".git"), 0o000);

    let report = scan(&f.store, &opts()).expect("scan");
    let again = scan(&f.store, &opts()).expect("scan");
    chmod(&f.root().join(".git"), 0o755);
    for rel in secrets {
        chmod(&f.root().join(rel), 0o644);
    }

    assert!(report.issues.is_empty(), "{:?}", report.issues);
    assert_eq!((report.tracked, report.hashed), (1, 1));
    assert_eq!(keys(&f), ["plain.txt"]);
    assert_eq!(again.changes(), 0);
    for c in changes(&f) {
        assert!(!path_excluded(&c.path), "{c:?}");
    }
}

// Acceptance check 5.
#[test]
fn a_scan_stopped_mid_run_and_rerun_writes_no_duplicates_and_leaves_the_store_unchanged() {
    // Stopped during the baseline.
    let f = fixture();
    put(f.root(), "a.txt", b"a");
    let stopped = scan_with(&f.store, &opts(), &mut |_| Err(FileStoreError::Fault));
    assert!(matches!(stopped, Err(FileStoreError::Fault)), "{stopped:?}");
    assert!(changes(&f).is_empty());
    assert!(tracked(&f).is_empty());
    assert!(scan(&f.store, &opts()).expect("rerun").baseline);
    assert_eq!(changes(&f).len(), 1);

    // Stopped after one of three change rows.
    for name in ["b.txt", "c.txt", "d.txt"] {
        put(f.root(), name, name.as_bytes());
    }
    let before = tree(f.root());
    let stopped = scan_with(&f.store, &opts(), &mut |n| {
        if n >= 1 {
            Err(FileStoreError::Fault)
        } else {
            Ok(())
        }
    });
    assert!(matches!(stopped, Err(FileStoreError::Fault)), "{stopped:?}");
    assert_eq!(changes(&f).len(), 1, "a stopped scan commits nothing");
    assert_eq!(keys(&f), ["a.txt"]);

    let rerun = scan(&f.store, &opts()).expect("rerun");
    assert_eq!(rerun.added, 3);
    assert_eq!(scan(&f.store, &opts()).expect("again").changes(), 0);
    let adds: Vec<String> = changes(&f)
        .into_iter()
        .filter(|c| c.kind == ChangeKind::Add)
        .map(|c| c.path)
        .collect();
    assert_eq!(adds, ["b.txt", "c.txt", "d.txt"]);
    assert_eq!(tree(f.root()), before, "a scan never writes the store");
}

// Error arm: an unreadable file or directory.
#[test]
fn an_unreadable_file_is_reported_and_its_state_does_not_advance() {
    let f = fixture();
    put(f.root(), "a.txt", b"one");
    put(f.root(), "sub/x.txt", b"x");
    scan(&f.store, &opts()).expect("baseline");

    put(f.root(), "a.txt", b"one two");
    chmod(&f.root().join("a.txt"), 0o000);
    put(f.root(), "n.txt", b"new");
    chmod(&f.root().join("n.txt"), 0o000);
    chmod(&f.root().join("sub"), 0o000);
    let report = scan(&f.store, &opts()).expect("scan");
    chmod(&f.root().join("sub"), 0o755);

    let issues: Vec<&str> = report.issues.iter().map(|i| i.path.as_str()).collect();
    assert_eq!(issues.len(), 3, "{:?}", report.issues);
    for path in ["a.txt", "n.txt", "sub"] {
        assert!(issues.contains(&path), "{path} not reported: {issues:?}");
    }
    assert_eq!(report.changes(), 0);
    assert_eq!(changes(&f).len(), 1, "nothing unread is recorded");
    let files = tracked(&f);
    assert_eq!(files["a.txt"].sha256, sha(b"one"), "the old state is kept");
    assert!(
        files.contains_key("sub/x.txt"),
        "an unread directory is no delete"
    );
    assert!(!files.contains_key("n.txt"));

    chmod(&f.root().join("a.txt"), 0o644);
    chmod(&f.root().join("n.txt"), 0o644);
    let healed = scan(&f.store, &opts()).expect("scan");
    assert!(healed.issues.is_empty());
    assert_eq!((healed.added, healed.modified, healed.deleted), (1, 1, 0));
}

// Error arm: the store is missing.
#[test]
fn a_missing_store_is_an_error_and_records_nothing() {
    let f = fixture();
    put(f.root(), "a.txt", b"a");
    scan(&f.store, &opts()).expect("baseline");
    let root = f.root().to_path_buf();

    fs::remove_dir_all(&root).expect("remove store");
    let gone = scan(&f.store, &opts());
    assert!(matches!(gone, Err(FileStoreError::Io { .. })), "{gone:?}");
    assert_eq!(changes(&f).len(), 1, "a missing store is no delete");
    assert_eq!(keys(&f), ["a.txt"]);
    let again = FileStore::at("t", &root, f.store.record_dir());
    assert!(
        matches!(again, Err(FileStoreError::StoreMissing { .. })),
        "{again:?}"
    );

    let assistants = f.base.path().join("assistants");
    let home = AssistantHome::under(&assistants, AssistantInstanceId::new("t").expect("id"));
    fs::create_dir_all(home.path()).expect("home");
    fs::write(home.config_path(), "id = \"t\"\n").expect("config");
    let none = FileStore::for_home(&home);
    assert!(
        matches!(none, Err(FileStoreError::NoProjectDir { .. })),
        "{none:?}"
    );
    let config = format!(
        "id = \"t\"\nproject_dir = {:?}\n",
        root.display().to_string()
    );
    fs::write(home.config_path(), config).expect("config");
    let missing = scan_home(&home, &opts());
    assert!(
        matches!(missing, Err(FileStoreError::StoreMissing { .. })),
        "{missing:?}"
    );
    assert!(
        !home.path().join(FILESTORE_DIR).exists(),
        "no record is created"
    );
}

// Error arm: the record is locked.
#[test]
fn a_locked_record_is_an_error_and_state_does_not_advance() {
    let f = fixture();
    scan(&f.store, &opts()).expect("baseline");
    put(f.root(), "b.txt", b"b");
    let holder =
        rusqlite::Connection::open(f.store.record_dir().join(RECORD_FILE)).expect("holder");
    holder.execute_batch("BEGIN EXCLUSIVE").expect("lock");

    let locked = scan(&f.store, &opts());
    assert!(
        matches!(locked, Err(FileStoreError::Locked { .. })),
        "{locked:?}"
    );
    let write = write_file(&f.store, "w.txt", b"w", &opts());
    assert!(
        matches!(write, Err(FileStoreError::Locked { .. })),
        "{write:?}"
    );
    assert!(
        !f.root().join("w.txt").exists(),
        "no write without its record"
    );

    holder.execute_batch("ROLLBACK").expect("unlock");
    assert_eq!(changes(&f).len(), 1);
    assert!(tracked(&f).is_empty());
    assert_eq!(scan(&f.store, &opts()).expect("scan").added, 1);
}

#[test]
fn links_are_recorded_and_never_followed() {
    let f = fixture();
    let outside = f.base.path().join("outside");
    put(&outside, "secret.txt", b"secret");
    symlink(&outside, f.root().join("out")).expect("dir link");
    symlink(outside.join("secret.txt"), f.root().join("s.lnk")).expect("file link");

    let report = scan(&f.store, &opts()).expect("scan");
    assert!(report.issues.is_empty(), "{:?}", report.issues);
    let files = tracked(&f);
    assert_eq!(keys(&f), ["out", "s.lnk"]);
    assert_eq!(files["out"].kind, EntryKind::Link);
    let target = outside.display().to_string();
    assert_eq!(files["out"].sha256, sha(target.as_bytes()));
    assert_ne!(files["s.lnk"].sha256, sha(b"secret"));

    for rel in ["out/new.txt", "s.lnk"] {
        let refused = write_file(&f.store, rel, b"x", &opts());
        assert!(
            matches!(refused, Err(FileStoreError::Refused { .. })),
            "{refused:?}"
        );
    }
    assert_eq!(tree(&outside).len(), 1);
    assert_eq!(
        fs::read(outside.join("secret.txt")).expect("read"),
        b"secret"
    );
}

#[test]
fn the_writer_refuses_paths_outside_or_excluded() {
    let f = fixture();
    for rel in [
        "",
        "../x",
        "/abs",
        "a/../b",
        "a//b",
        "a/./b",
        "a/",
        ".git/config",
        "x/.env.local",
    ] {
        let refused = write_file(&f.store, rel, b"x", &opts());
        assert!(
            matches!(refused, Err(FileStoreError::Refused { .. })),
            "{rel}: {refused:?}"
        );
    }
    assert!(!f.base.path().join("x").exists());
    assert!(tree(f.root()).is_empty());
}

#[test]
fn an_mtime_only_change_writes_no_row() {
    let f = fixture();
    put(f.root(), "a.txt", b"a");
    scan(&f.store, &opts()).expect("baseline");
    let before = tracked(&f)["a.txt"].mtime_ns;
    let file = fs::File::options()
        .write(true)
        .open(f.root().join("a.txt"))
        .expect("open");
    file.set_modified(SystemTime::now() + Duration::from_secs(120))
        .expect("touch");
    drop(file);

    let report = scan(&f.store, &opts()).expect("scan");
    assert_eq!((report.hashed, report.changes()), (1, 0));
    assert_ne!(tracked(&f)["a.txt"].mtime_ns, before);
    assert_eq!(changes(&f).len(), 1);
    assert_eq!(scan(&f.store, &opts()).expect("scan").hashed, 0);
}

#[test]
fn pruning_drops_rows_past_the_age_or_count_bound() {
    let f = fixture();
    scan(&f.store, &opts()).expect("baseline");
    let conn = rusqlite::Connection::open(f.store.record_dir().join(RECORD_FILE)).expect("conn");
    let now = chrono::Utc::now().timestamp_millis();
    for (n, at) in std::iter::repeat_n(0_i64, 5)
        .chain(std::iter::repeat_n(now, 10))
        .enumerate()
    {
        conn.execute(
            "INSERT INTO changes (at, kind, path, who) VALUES (?1, 'add', ?2, 'outside')",
            rusqlite::params![at, format!("f{n}")],
        )
        .expect("insert");
    }
    drop(conn);

    let bounds = PruneBounds {
        max_age: PruneBounds::DEFAULT.max_age,
        max_rows: 4,
    };
    let options = Options {
        prune: bounds,
        ..opts()
    };
    let report = scan(&f.store, &options).expect("scan");
    assert_eq!(report.pruned, 5 + 7);
    let paths: Vec<String> = changes(&f).into_iter().map(|c| c.path).collect();
    assert_eq!(paths, ["f11", "f12", "f13", "f14"]);
}

#[test]
fn the_record_is_private_and_outside_the_store() {
    let f = fixture();
    scan(&f.store, &opts()).expect("scan");
    let mode = |p: &Path| fs::metadata(p).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode(f.store.record_dir()), 0o700);
    assert_eq!(mode(&f.store.record_dir().join(RECORD_FILE)), 0o600);
    assert!(!f.store.record_dir().starts_with(f.root()));

    let inside = FileStore::at("t", f.root(), &f.root().join(FILESTORE_DIR));
    assert!(
        matches!(inside, Err(FileStoreError::InvalidStore { .. })),
        "{inside:?}"
    );
}

#[test]
fn log_lines_show_no_content() {
    let f = fixture();
    put(f.root(), "secret.txt", b"TOPSECRETCONTENT");
    scan(&f.store, &opts()).expect("baseline");
    put(f.root(), "secret.txt", b"TOPSECRETCONTENT, changed");
    scan(&f.store, &opts()).expect("scan");

    let lines: Vec<String> = record(&f)
        .recent(10)
        .expect("recent")
        .iter()
        .map(cli::log_line)
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(lines.iter().all(|l| !l.contains("TOPSECRET")), "{lines:?}");
    let digest = sha(b"TOPSECRETCONTENT, changed");
    assert!(
        lines[0].contains("\tmodify\toutside\tsecret.txt\t"),
        "{}",
        lines[0]
    );
    assert!(lines[0].contains(&format!("sha256={}", &digest[..12])));
    assert!(
        lines[1].contains("\tbaseline\toutside\t(store)\t"),
        "{}",
        lines[1]
    );
}

/// Poll `check` every 20 ms for up to 5 s.
async fn wait_for(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..250 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// The home's changes, or none while the record is absent or busy.
fn home_changes(home: &AssistantHome) -> Vec<Change> {
    match Record::open_existing(&home.path().join(FILESTORE_DIR), Duration::from_millis(50)) {
        Ok(Some(record)) => record.recent(usize::MAX).unwrap_or_default(),
        _ => Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runner_scans_at_start_and_again_each_interval() {
    let base = tempfile::tempdir().expect("tempdir");
    let store = base.path().join("store");
    put(&store, "a.txt", b"a");
    let assistants = base.path().join("assistants");
    let home = AssistantHome::under(&assistants, AssistantInstanceId::new("t").expect("id"));
    fs::create_dir_all(home.path()).expect("home");
    let config = format!(
        "id = \"t\"\nproject_dir = {:?}\n",
        store.display().to_string()
    );
    fs::write(home.config_path(), config).expect("config");
    let log_path = base.path().join("t.log");
    let log = Arc::new(InstanceLog::at(&log_path));

    let task = periodic::spawn(vec![(home.clone(), log)], Duration::from_millis(50));
    wait_for("the start scan's baseline", || {
        home_changes(&home)
            .iter()
            .any(|c| c.kind == ChangeKind::Baseline)
    })
    .await;
    put(&store, "b.txt", b"b");
    wait_for("an interval scan's add", || {
        home_changes(&home)
            .iter()
            .any(|c| c.kind == ChangeKind::Add && c.path == "b.txt")
    })
    .await;
    task.abort();

    let logged = fs::read_to_string(&log_path).expect("log");
    assert!(logged.contains("baseline written"), "{logged}");
    assert!(logged.contains("1 added"), "{logged}");
}

// Fix round: an entry whose type cannot be read may be a directory.
#[test]
fn an_unread_entry_type_blocks_deletes_under_it() {
    let row = |sha: &str| FileRow {
        kind: EntryKind::File,
        size: 1,
        mtime_ns: 1,
        ctime_ns: 1,
        inode: 1,
        sha256: sha.to_string(),
    };
    let prev: BTreeMap<String, FileRow> =
        [("d/x".to_string(), row("aa")), ("d".to_string(), row("bb"))]
            .into_iter()
            .collect();
    // The entry `d` alone in `kept`, as the type-error arm left it before
    // the fix: `d/x` must still not read as deleted.
    let mut walk = Walk::default();
    walk.kept.insert("d".to_string());
    assert!(!walk.may_delete("d/x"));
    assert!(!walk.may_delete("d"));
    assert!(diff(&prev, &walk).removed.is_empty());
}

// Architect item (a): a replacement that keeps size and mtime.
#[test]
fn a_replacement_with_the_same_size_and_mtime_is_recorded() {
    let f = fixture();
    put(f.root(), "a.txt", b"aaaa");
    scan(&f.store, &opts()).expect("baseline");
    let path = f.root().join("a.txt");
    let mtime = fs::metadata(&path)
        .expect("meta")
        .modified()
        .expect("mtime");
    fs::write(&path, b"bbbb").expect("replace");
    let file = fs::File::options().write(true).open(&path).expect("open");
    file.set_modified(mtime).expect("set mtime back");
    drop(file);
    assert_eq!(
        fs::metadata(&path)
            .expect("meta")
            .modified()
            .expect("mtime"),
        mtime
    );

    let report = scan(&f.store, &opts()).expect("scan");
    assert_eq!(report.modified, 1, "{report:?}");
    let last = changes(&f).pop().expect("row");
    assert_eq!(last.kind, ChangeKind::Modify);
    assert_eq!(last.sha256, Some(sha(b"bbbb")));
    assert_eq!(last.prev_sha256, Some(sha(b"aaaa")));
}

// Architect item (a): the periodic full rehash.
#[test]
fn a_full_rehash_finds_a_change_the_stamp_missed() {
    let base = fixture();
    let f = Fixture {
        store: base.store.clone().with_full_rehash_every(3),
        base: base.base,
    };
    put(f.root(), "a.txt", b"a");
    assert!(!scan(&f.store, &opts()).expect("scan 1").full_rehash);
    // A change the stamp cannot show: the record's digest is made stale.
    let conn = rusqlite::Connection::open(f.store.record_dir().join(RECORD_FILE)).expect("conn");
    conn.execute("UPDATE files SET sha256 = 'stale' WHERE path = 'a.txt'", [])
        .expect("tamper");
    drop(conn);
    let second = scan(&f.store, &opts()).expect("scan 2");
    assert_eq!(
        (second.full_rehash, second.hashed, second.changes()),
        (false, 0, 0)
    );

    let third = scan(&f.store, &opts()).expect("scan 3");
    assert!(third.full_rehash);
    assert_eq!((third.hashed, third.modified), (1, 1), "{third:?}");
    let last = changes(&f).pop().expect("row");
    assert_eq!(last.prev_sha256.as_deref(), Some("stale"));
    assert_eq!(last.sha256, Some(sha(b"a")));
    assert!(!scan(&f.store, &opts()).expect("scan 4").full_rehash);
}

// Architect item (b): an incomplete scan is recorded and records no delete.
#[test]
fn an_incomplete_scan_is_logged_and_records_no_delete() {
    let f = fixture();
    put(f.root(), "a.txt", b"a");
    put(f.root(), "sub/x.txt", b"x");
    assert!(scan(&f.store, &opts()).expect("baseline").complete);
    fs::remove_file(f.root().join("a.txt")).expect("rm");
    chmod(&f.root().join("sub"), 0o000);
    let report = scan(&f.store, &opts());
    chmod(&f.root().join("sub"), 0o755);
    let report = report.expect("scan");

    assert!(!report.complete);
    assert_eq!(report.deleted, 0, "an incomplete scan records no delete");
    assert!(report.summary().contains("INCOMPLETE"));
    assert_eq!(keys(&f), ["a.txt", "sub/x.txt"]);
    assert_eq!(changes(&f).len(), 1);
    let scans = record(&f).incomplete_scans(10).expect("scans");
    assert_eq!(scans.len(), 1, "{scans:?}");
    assert_eq!((scans[0].blind, scans[0].errors), (1, 1));
    assert_eq!(scans[0].scan_id, report.scan_id);
    let line = cli::scan_line(&scans[0]);
    assert!(
        line.contains("\tincomplete\t") && line.contains("blind=1"),
        "{line}"
    );

    let healed = scan(&f.store, &opts()).expect("scan");
    assert!(healed.complete);
    assert_eq!(healed.deleted, 1);
    assert_eq!(record(&f).incomplete_scans(10).expect("scans").len(), 1);
}

/// Sets an environment variable for one `#[serial]` test, restoring it on drop.
struct EnvGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &Path) -> Self {
        let prev = std::env::var_os(key);
        // SAFETY: the only caller is `#[serial]`, as every test that sets this variable is.
        unsafe { std::env::set_var(key, value) };
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        // SAFETY: as in `set`.
        unsafe {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

// The record sits under ta's resolved assistants root, never a fixed path.
#[test]
#[serial_test::serial]
fn the_record_follows_an_overridden_assistants_root() {
    let base = tempfile::tempdir().expect("tempdir");
    let root = base.path().join("scratch-assistants");
    let store = base.path().join("store");
    put(&store, "a.txt", b"a");
    let _root = EnvGuard::set(ASSISTANTS_DIR_ENV, &root);
    let home = AssistantHome::for_instance("t").expect("home");
    assert_eq!(home.path(), root.join("t"));
    fs::create_dir_all(home.path()).expect("home dir");
    let config = format!(
        "id = \"t\"\nproject_dir = {:?}\n",
        store.display().to_string()
    );
    fs::write(home.config_path(), config).expect("config");

    assert!(scan_home(&home, &opts()).expect("scan").baseline);
    assert!(
        root.join("t")
            .join(FILESTORE_DIR)
            .join(RECORD_FILE)
            .is_file()
    );
    assert!(!store.join(FILESTORE_DIR).exists());
}

// Bounded round, red-first: on 8f81a1a6a1 the walk resolved `root` by path,
// so `read_dir` followed the link, the scan returned `Ok`, recorded
// `secret.txt` from outside and deleted `a.txt`; the `matches!` fails there.
#[test]
fn a_store_root_swapped_for_a_link_is_never_read() {
    let f = fixture();
    put(f.root(), "a.txt", b"a");
    scan(&f.store, &opts()).expect("baseline");
    let outside = f.base.path().join("outside");
    put(&outside, "secret.txt", b"secret");
    fs::rename(f.root(), f.base.path().join("store-moved")).expect("move store");
    symlink(&outside, f.root()).expect("swap in a link");

    let swapped = scan(&f.store, &opts());
    assert!(
        matches!(swapped, Err(FileStoreError::Io { .. })),
        "{swapped:?}"
    );
    assert_eq!(keys(&f), ["a.txt"], "nothing outside is recorded");
    assert_eq!(changes(&f).len(), 1, "no add and no delete");
}

// Bounded round: a directory listed as a directory, then swapped for a link
// just before the walk opens it, is refused and reported, never read.
#[test]
fn a_directory_swapped_for_a_link_mid_walk_is_never_read() {
    let f = fixture();
    put(f.root(), "d/x.txt", b"x");
    scan(&f.store, &opts()).expect("baseline");
    let outside = f.base.path().join("outside");
    put(&outside, "secret.txt", b"secret");
    let (root, base, target) = (
        f.root().to_path_buf(),
        f.base.path().to_path_buf(),
        outside.clone(),
    );
    super::walk::seam::BEFORE_DIR.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |rel: &str| {
            if rel == "d" {
                fs::rename(root.join("d"), base.join("d-moved")).expect("move d");
                symlink(&target, root.join("d")).expect("swap in a link");
            }
        }));
    });
    let report = scan(&f.store, &opts());
    super::walk::seam::BEFORE_DIR.with(|hook| *hook.borrow_mut() = None);
    let report = report.expect("scan");

    assert!(!report.complete, "{report:?}");
    assert!(
        report.issues.iter().any(|i| i.path == "d"),
        "{:?}",
        report.issues
    );
    assert_eq!(keys(&f), ["d/x.txt"], "nothing outside, and no delete");
    assert_eq!(changes(&f).len(), 1);
    assert_eq!(
        fs::read(outside.join("secret.txt")).expect("read"),
        b"secret"
    );
}

// Bounded round, red-first: on 8f81a1a6a1 the writer took `prev` from the
// record, so it wrote one `assistant` modify with prev A and no `outside`
// row; `rows.len() == 2` fails there. The second half wrote no row at all.
#[test]
fn an_outside_edit_before_a_ta_write_is_recorded_first() {
    let f = fixture();
    put(f.root(), "a.md", b"A");
    scan(&f.store, &opts()).expect("baseline");
    fs::write(f.root().join("a.md"), b"BB").expect("outside edit");

    write_file(&f.store, "a.md", b"CCC", &opts()).expect("write");
    let rows: Vec<Change> = changes(&f).into_iter().skip(1).collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].kind, rows[0].who),
        (ChangeKind::Modify, Who::Outside)
    );
    assert_eq!(rows[0].sha256, Some(sha(b"BB")));
    assert_eq!(rows[0].prev_sha256, Some(sha(b"A")));
    assert_eq!(
        (rows[1].kind, rows[1].who),
        (ChangeKind::Modify, Who::Assistant)
    );
    assert_eq!(rows[1].sha256, Some(sha(b"CCC")));
    assert_eq!(rows[1].prev_sha256, Some(sha(b"BB")));
    assert_eq!(scan(&f.store, &opts()).expect("scan").changes(), 0);

    // An outside delete, then a write of the bytes the record already holds.
    fs::remove_file(f.root().join("a.md")).expect("outside delete");
    write_file(&f.store, "a.md", b"CCC", &opts()).expect("write");
    let rows: Vec<Change> = changes(&f).into_iter().skip(3).collect();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(
        (rows[0].kind, rows[0].who),
        (ChangeKind::Delete, Who::Outside)
    );
    assert_eq!(rows[0].prev_sha256, Some(sha(b"CCC")));
    assert_eq!(
        (rows[1].kind, rows[1].who),
        (ChangeKind::Add, Who::Assistant)
    );
    assert_eq!(rows[1].prev_sha256, None);
}

/// One write made from inside a scan's walk, and its result.
type WalkWrites = std::rc::Rc<std::cell::RefCell<Vec<(String, Result<WriteOutcome, String>)>>>;

// #14804, red-first: on ff2f43e1a8 the scan held the record's lock across
// the walk, so both writes below waited 100 ms and failed `Locked`. Without
// the commit-time re-check, `seen.md` would also get an `outside` add and
// `unseen.md` an `outside` delete.
#[test]
fn a_ta_write_during_a_scan_walk_is_not_blocked_and_is_recorded_once() {
    let f = fixture();
    put(f.root(), "x/old.md", b"x");
    put(f.root(), "y/old.md", b"y");
    scan(&f.store, &opts()).expect("baseline");
    let store = f.store.clone();
    let writes = WalkWrites::default();
    let out = std::rc::Rc::clone(&writes);
    let mut first: Option<String> = None;
    super::walk::seam::BEFORE_DIR.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |rel: &str| {
            let Some(done) = first.clone() else {
                first = Some(rel.to_string());
                return;
            };
            // Depth-first: `done` is fully walked, `rel` is about to be.
            for path in [format!("{done}/unseen.md"), format!("{rel}/seen.md")] {
                let result =
                    write_file(&store, &path, path.as_bytes(), &opts()).map_err(|e| e.to_string());
                out.borrow_mut().push((path, result));
            }
        }));
    });
    let report = scan(&f.store, &opts());
    super::walk::seam::BEFORE_DIR.with(|hook| *hook.borrow_mut() = None);
    let report = report.expect("scan");

    let writes = writes.borrow();
    assert_eq!(writes.len(), 2, "{writes:?}");
    for (path, result) in writes.iter() {
        let outcome = result
            .as_ref()
            .expect("a write during a walk is not blocked");
        assert_eq!(outcome.kind, Some(ChangeKind::Add), "{path}");
    }
    assert_eq!(report.changes(), 0, "{report:?}");
    let rows = changes(&f);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(
        rows[1..].iter().all(|c| c.who == Who::Assistant),
        "{rows:?}"
    );
    assert_eq!(tracked(&f).len(), 4);
    assert_eq!(scan(&f.store, &opts()).expect("again").changes(), 0);
    assert_eq!(changes(&f).len(), 3);
}
