//! End-to-end coverage for `tm archive run` (#12739).
//!
//! Every path is a temp dir; the destination is object_store's local
//! filesystem store (`file://`), optionally wrapped to record or fail puts.
//! Nothing here reaches the network or the real home directory.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use chrono::TimeZone;
use trusty_common::log_drain::{
    Bytes, DestinationUri, ObjectMeta, ObjectStoreDestination, PutMeta,
};

use super::ledger::LedgerLine;
use super::test_secrets::{SEEDED, prompt_log_with_secrets, transcript_with_secrets};
use super::*;

const FIXTURE: &str = include_str!("testdata/transcript.jsonl");

/// 2026-12-04T12:00:00Z — the run's clock.
fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 4, 12, 0, 0)
        .single()
        .expect("valid")
}

/// 2026-12-02T12:00:00Z — closed: before today and two days old.
fn closed_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(now().timestamp() as u64 - 2 * 86_400)
}

/// One hour before `now()` — still open.
fn open_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(now().timestamp() as u64 - 3_600)
}

fn put_file(path: &Path, body: &str, mtime: SystemTime) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, body).expect("write");
    std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open")
        .set_modified(mtime)
        .expect("set mtime");
}

/// A home with one session, its sub-agent, one prompt-log file, and one
/// transcript still being written.
struct Home {
    _tmp: tempfile::TempDir,
    opts: ArchiveOptions,
    session: PathBuf,
    subagent: PathBuf,
    prompt_log: PathBuf,
    open_session: PathBuf,
}

fn home() -> Home {
    let tmp = tempfile::tempdir().expect("tempdir");
    let projects = tmp.path().join(".claude/projects");
    let logs = tmp.path().join("data/logs");
    let session = projects.join("-Users-me-proj/s-1.jsonl");
    let subagent = projects.join("-Users-me-proj/s-1/subagents/agent-abc.jsonl");
    let prompt_log = logs.join("enriched-prompts.2026-12-02.jsonl");
    let open_session = projects.join("-Users-me-proj/s-open.jsonl");
    put_file(&session, FIXTURE, closed_time());
    put_file(&subagent, FIXTURE, closed_time());
    put_file(
        &projects.join("-Users-me-proj/s-1/subagents/agent-abc.meta.json"),
        "{}",
        closed_time(),
    );
    put_file(
        &prompt_log,
        "{\"trigger_prompt\":\"hello\"}\n",
        closed_time(),
    );
    put_file(&open_session, FIXTURE, open_time());
    let opts = ArchiveOptions {
        claude_projects: vec![projects],
        prompt_log_dir: logs.clone(),
        ledger_path: logs.join(".archive-ledger.jsonl"),
        manifest_path: tmp.path().join("state/manifest.json"),
        host: "Test-Host.local".to_string(),
        machine_id: "ABC123def456".to_string(),
        key_prefix: "team".to_string(),
        min_age_days: 1,
        now: now(),
    };
    Home {
        _tmp: tmp,
        opts,
        session,
        subagent,
        prompt_log,
        open_session,
    }
}

async fn file_dest(root: &Path) -> ObjectStoreDestination {
    let uri = DestinationUri::parse(&format!("file://{}", root.display())).expect("uri");
    ObjectStoreDestination::connect(&uri)
        .await
        .expect("connect")
}

/// Records every put body and optionally fails puts whose key contains `fail_on`.
#[derive(Debug)]
struct TestDest {
    inner: ObjectStoreDestination,
    fail_on: Option<&'static str>,
    puts: Mutex<Vec<(String, Bytes)>>,
    /// Refuse every read, as an `s3:PutObject`-only role does (F3).
    write_only: bool,
}

impl TestDest {
    fn refuse_read(&self, op: &str, key: &str) -> Result<(), DrainError> {
        if self.write_only {
            return Err(DrainError::Manifest {
                key: key.to_string(),
                reason: format!("AccessDenied: {op}"),
            });
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl LogDestination for TestDest {
    async fn put(&self, key: &str, body: Bytes, meta: PutMeta) -> Result<(), DrainError> {
        if self.fail_on.is_some_and(|f| key.contains(f)) {
            return Err(DrainError::Manifest {
                key: key.to_string(),
                reason: "injected put failure".to_string(),
            });
        }
        self.puts
            .lock()
            .expect("lock")
            .push((key.to_string(), body.clone()));
        self.inner.put(key, body, meta).await
    }
    async fn head(&self, key: &str) -> Result<Option<ObjectMeta>, DrainError> {
        self.refuse_read("head", key)?;
        self.inner.head(key).await
    }
    async fn get(&self, key: &str) -> Result<Option<Bytes>, DrainError> {
        self.refuse_read("get", key)?;
        self.inner.get(key).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, DrainError> {
        self.refuse_read("list", prefix)?;
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> Result<(), DrainError> {
        self.inner.delete(key).await
    }
    fn cache_namespace(&self) -> &str {
        self.inner.cache_namespace()
    }
}

async fn test_dest(root: &Path, fail_on: Option<&'static str>) -> TestDest {
    TestDest {
        inner: file_dest(root).await,
        fail_on,
        puts: Mutex::new(Vec::new()),
        write_only: false,
    }
}

fn ledger_lines(path: &Path) -> Vec<LedgerLine> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).expect("ledger line parses"))
        .collect()
}

fn gunzip(raw: &[u8]) -> String {
    let mut text = String::new();
    flate2::read::GzDecoder::new(raw)
        .read_to_string(&mut text)
        .expect("gunzip");
    text
}

fn sha_hex(path: &Path) -> String {
    format!("{:x}", Sha256::digest(std::fs::read(path).expect("read")))
}

#[test]
fn discover_finds_closed_transcripts_subagents_and_prompt_logs() {
    let h = home();
    let found = sources::discover(&h.opts.claude_projects, &h.opts.prompt_log_dir, now(), 1);
    let paths: Vec<&Path> = found.iter().map(|f| f.path.as_path()).collect();
    assert_eq!(paths.len(), 3, "{paths:?}");
    assert!(paths.contains(&h.session.as_path()));
    assert!(paths.contains(&h.subagent.as_path()));
    assert!(paths.contains(&h.prompt_log.as_path()));
}

#[test]
fn discover_skips_files_modified_today() {
    let h = home();
    // The open session is excluded at min_age 1; a 3-day minimum excludes all.
    let found = sources::discover(&h.opts.claude_projects, &h.opts.prompt_log_dir, now(), 1);
    assert!(found.iter().all(|f| f.path != h.open_session));
    let none = sources::discover(&h.opts.claude_projects, &h.opts.prompt_log_dir, now(), 3);
    assert!(none.is_empty(), "{none:?}");
}

#[tokio::test]
async fn object_keys_follow_the_v1_layout() {
    let h = home();
    let report = run(&h.opts, None).await.expect("dry run");
    let keys: Vec<&str> = report.planned.iter().map(|(_, k)| k.as_str()).collect();
    assert!(
        keys.contains(&"v1/test-host-abc123def456/-Users-me-proj/2026/12/03/s-1.jsonl.gz"),
        "{keys:?}"
    );
    assert!(
        keys.contains(
            &"v1/test-host-abc123def456/-Users-me-proj/2026/12/03/s-1/subagents/agent-abc.jsonl.gz"
        ),
        "{keys:?}"
    );
    assert!(
        keys.contains(
            &"v1/test-host-abc123def456/trusty-memory-prompt-log/2026/12/02/enriched-prompts.2026-12-02.jsonl.gz"
        ),
        "{keys:?}"
    );
}

#[tokio::test]
async fn ledger_line_is_written_only_after_a_confirmed_put() {
    let h = home();
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = test_dest(dest_root.path(), None).await;
    let report = run(&h.opts, Some(&dest)).await.expect("run");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.uploaded, 3);

    // Only the prompt-log upload is recorded in the prompt-log ledger.
    let lines = ledger_lines(&h.opts.ledger_path);
    assert_eq!(lines.len(), 1, "{lines:?}");
    let log_line = lines
        .iter()
        .find(|l| l.file == "enriched-prompts.2026-12-02.jsonl")
        .expect("prompt-log line");
    assert_eq!(log_line.sha256, sha_hex(&h.prompt_log));
    assert_eq!(
        log_line.key,
        "team/v1/test-host-abc123def456/trusty-memory-prompt-log/2026/12/02/enriched-prompts.2026-12-02.jsonl.gz"
    );
    // Every ledger key names an object the destination holds.
    for line in &lines {
        let relative = line.key.strip_prefix("team/").expect("prefixed");
        assert!(
            dest.head(relative).await.expect("head").is_some(),
            "{relative}"
        );
    }

    // A second run uploads nothing and writes no new line.
    let again = run(&h.opts, Some(&dest)).await.expect("second run");
    assert_eq!(again.uploaded, 0);
    assert_eq!(again.skipped_unchanged, 3);
    assert_eq!(ledger_lines(&h.opts.ledger_path).len(), 1);
}

#[tokio::test]
async fn failed_put_writes_no_ledger_line() {
    let h = home();
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = test_dest(dest_root.path(), Some("trusty-memory-prompt-log")).await;
    let report = run(&h.opts, Some(&dest)).await.expect("run");
    assert_eq!(report.errors.len(), 1, "{:?}", report.errors);
    assert_eq!(report.uploaded, 2, "the two transcripts still upload");
    let lines = ledger_lines(&h.opts.ledger_path);
    assert!(
        lines.is_empty(),
        "a failed put must leave no line for the prompt log: {lines:?}"
    );
}

#[tokio::test]
async fn dry_run_uploads_and_records_nothing() {
    let h = home();
    let report = run(&h.opts, None).await.expect("dry run");
    assert_eq!(report.considered, 3);
    assert_eq!(report.planned.len(), 3);
    assert_eq!(report.uploaded, 0);
    assert!(!h.opts.ledger_path.exists(), "no ledger on a dry run");
    assert!(!h.opts.manifest_path.exists(), "no manifest on a dry run");
}

#[tokio::test]
async fn local_files_are_never_modified() {
    let h = home();
    let all = [&h.session, &h.subagent, &h.prompt_log, &h.open_session];
    let before: Vec<(Vec<u8>, SystemTime)> = all
        .iter()
        .map(|p| {
            let meta = std::fs::metadata(p).expect("meta");
            (
                std::fs::read(p).expect("read"),
                meta.modified().expect("mtime"),
            )
        })
        .collect();
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = test_dest(dest_root.path(), None).await;
    run(&h.opts, Some(&dest)).await.expect("run");
    for (path, (bytes, mtime)) in all.iter().zip(before) {
        assert!(path.exists(), "{} was deleted", path.display());
        let meta = std::fs::metadata(path).expect("meta");
        assert_eq!(
            std::fs::read(path).expect("read"),
            bytes,
            "{}",
            path.display()
        );
        assert_eq!(meta.modified().expect("mtime"), mtime, "{}", path.display());
    }
}

#[tokio::test]
async fn uploaded_bytes_carry_no_seeded_secret() {
    let h = home();
    put_file(&h.session, &transcript_with_secrets(), closed_time());
    put_file(&h.prompt_log, &prompt_log_with_secrets(), closed_time());
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = test_dest(dest_root.path(), None).await;
    let report = run(&h.opts, Some(&dest)).await.expect("run");
    assert!(report.errors.is_empty(), "{:?}", report.errors);

    let puts = dest.puts.lock().expect("lock").clone();
    let bodies: Vec<(String, String)> = puts
        .iter()
        .filter(|(k, _)| k.ends_with(".gz"))
        .map(|(k, b)| (k.clone(), gunzip(b)))
        .collect();
    assert_eq!(bodies.len(), 3, "session, sub-agent, prompt log");
    for (key, text) in &bodies {
        for (kind, _, needle) in SEEDED {
            assert!(!text.contains(needle), "{kind} reached `{key}`:\n{text}");
        }
    }
    // The assistant text carrying each secret was uploaded, redacted.
    let session = &bodies
        .iter()
        .find(|(k, _)| k.ends_with("/s-1.jsonl.gz"))
        .expect("session body")
        .1;
    assert!(session.contains("\"type\":\"assistant\""));
    assert!(session.contains("I saw [REDACTED:"), "{session}");
}

/// F1: transcripts under tm's managed config dir and under `~/.claude` are
/// both found, and a root reached twice (a symlink to the first) adds nothing.
#[test]
fn discover_reads_both_roots_once() {
    let h = home();
    let managed = h
        ._tmp
        .path()
        .join(".trusty-tools/trusty-mpm/claude-config/projects");
    let managed_session = managed.join("-Users-me-other/s-2.jsonl");
    put_file(&managed_session, FIXTURE, closed_time());
    let alias = h._tmp.path().join("alias-projects");
    std::os::unix::fs::symlink(&h.opts.claude_projects[0], &alias).expect("symlink");
    let roots = vec![managed, h.opts.claude_projects[0].clone(), alias];
    let found = sources::discover(&roots, &h.opts.prompt_log_dir, now(), 1);
    let paths: Vec<&Path> = found.iter().map(|f| f.path.as_path()).collect();
    assert_eq!(
        paths.len(),
        4,
        "3 from ~/.claude once, 1 managed: {paths:?}"
    );
    assert!(paths.contains(&managed_session.as_path()));
    assert!(paths.contains(&h.session.as_path()));
}

/// F2: a second run over unchanged files skips them on their stat alone. The
/// sources are made unreadable first, so any read would surface as an error.
#[tokio::test]
async fn second_run_with_no_changes_reads_no_source() {
    use std::os::unix::fs::PermissionsExt;
    let h = home();
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = test_dest(dest_root.path(), None).await;
    let first = run(&h.opts, Some(&dest)).await.expect("first run");
    assert_eq!(first.uploaded, 3);
    assert!(h.opts.manifest_path.exists(), "the local manifest is saved");

    let sources = [&h.session, &h.subagent, &h.prompt_log];
    for path in sources {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    }
    let second = run(&h.opts, Some(&dest)).await;
    for path in sources {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let second = second.expect("second run");
    assert!(
        second.errors.is_empty(),
        "a source was read: {:?}",
        second.errors
    );
    assert_eq!(second.uploaded, 0);
    assert_eq!(second.skipped_unchanged, 3);
    assert!(second.planned.is_empty(), "nothing was prepared");
}

/// F3: under a write-only uploader (`get`, `head` and `list` refused) the run
/// still uploads every file and writes the prompt-log ledger line.
#[tokio::test]
async fn write_only_destination_still_uploads_and_records() {
    let h = home();
    let dest_root = tempfile::tempdir().expect("tempdir");
    let mut dest = test_dest(dest_root.path(), None).await;
    dest.write_only = true;
    let report = run(&h.opts, Some(&dest)).await.expect("run");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.uploaded, 3);
    assert_eq!(ledger_lines(&h.opts.ledger_path).len(), 1);

    let again = run(&h.opts, Some(&dest)).await.expect("second run");
    assert_eq!(
        again.uploaded, 0,
        "the local manifest alone decides the skip"
    );
}

/// M3: the id is minted once and reused; another machine (another state dir)
/// gets another id, so the two never share a key prefix.
#[test]
fn machine_id_is_stable_and_differs_between_machines() {
    let a = tempfile::tempdir().expect("tempdir");
    let b = tempfile::tempdir().expect("tempdir");
    assert_eq!(machine::machine_id(a.path(), false).expect("read"), None);
    let first = machine::machine_id(a.path(), true)
        .expect("mint")
        .expect("id");
    let again = machine::machine_id(a.path(), true)
        .expect("read")
        .expect("id");
    assert_eq!(first, again, "stable across runs");
    let other = machine::machine_id(b.path(), true)
        .expect("mint")
        .expect("id");
    assert_ne!(first, other);

    let ta = target("MacBook-Pro.local", &first);
    let tb = target("MacBook-Pro.local", &other);
    assert_ne!(ta.object_key("x"), tb.object_key("x"));
    assert!(ta.object_key("x").starts_with("v1/macbook-pro-"));
}

#[test]
fn manifest_path_differs_per_destination() {
    let dir = Path::new("/state");
    let a = manifest_path(dir, "s3://a (profile p)");
    assert_eq!(a, manifest_path(dir, "s3://a (profile p)"));
    assert_ne!(a, manifest_path(dir, "s3://b (profile p)"));
    assert!(a.starts_with(dir));
}
