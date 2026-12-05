//! Coverage for [`super::run_prepared`] and [`super::gzip_body`] (#12739).
//!
//! Every test uses a real `file://` destination over a temp dir.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::super::{
    CollectedFile, DestinationUri, DrainConfig, DrainTarget, LogDestination, ObjectStoreDestination,
};
use super::{gzip_body, run_prepared};

async fn file_dest(root: &Path) -> ObjectStoreDestination {
    let uri = DestinationUri::parse(&format!("file://{}", root.display())).expect("file uri");
    ObjectStoreDestination::connect(&uri)
        .await
        .expect("local destination connects")
}

fn target() -> DrainTarget {
    DrainTarget {
        owner: "v1".to_string(),
        project: "host-a".to_string(),
    }
}

fn prepared(relative_key: &str, body: &str, sha: &str) -> CollectedFile {
    CollectedFile {
        relative_key: relative_key.to_string(),
        body: gzip_body(body.as_bytes()).expect("gzip"),
        sha256_plaintext: sha.to_string(),
        plaintext_len: body.len() as u64,
        mtime_unix: 1_700_000_000,
        source_path: Path::new("/src").join(relative_key),
    }
}

/// Each put lands under the target's key, the hook sees exactly those keys,
/// and the stored object gunzips back to the body.
#[tokio::test]
async fn run_prepared_uploads_and_confirms_each_put() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let state = tempfile::tempdir().expect("tempdir");
    let dest = file_dest(dest_root.path()).await;
    let cfg = DrainConfig::new(state.path());
    let t = target();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&seen);
    let mut hook = move |_: &CollectedFile, key: &str| {
        sink.lock().expect("lock").push(key.to_string());
        Ok(())
    };

    let files = vec![
        prepared("proj/2026/12/04/a.jsonl.gz", "{\"a\":1}\n", "aaa"),
        prepared("proj/2026/12/04/b.jsonl.gz", "{\"b\":2}\n", "bbb"),
    ];
    let report = run_prepared(&cfg, &dest, &t, files, &mut hook)
        .await
        .expect("run_prepared");

    assert_eq!(report.uploaded, 2);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let keys = seen.lock().expect("lock").clone();
    assert_eq!(
        keys,
        vec![
            "v1/host-a/proj/2026/12/04/a.jsonl.gz".to_string(),
            "v1/host-a/proj/2026/12/04/b.jsonl.gz".to_string(),
        ]
    );
    let raw = dest
        .get(&keys[0])
        .await
        .expect("get")
        .expect("object exists");
    let mut text = String::new();
    flate2::read::GzDecoder::new(&raw[..])
        .read_to_string(&mut text)
        .expect("gunzip");
    assert_eq!(text, "{\"a\":1}\n");
}

/// A second pass over the same file and digest uploads nothing and calls no
/// hook: the manifest skip applies to prepared files too.
#[tokio::test]
async fn run_prepared_skips_an_unchanged_file() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let state = tempfile::tempdir().expect("tempdir");
    let dest = file_dest(dest_root.path()).await;
    let cfg = DrainConfig::new(state.path());
    let t = target();
    let mut accept = |_: &CollectedFile, _: &str| Ok(());
    let first = run_prepared(
        &cfg,
        &dest,
        &t,
        vec![prepared("p/f.jsonl.gz", "x\n", "s1")],
        &mut accept,
    )
    .await
    .expect("first pass");
    assert_eq!(first.uploaded, 1);

    let mut calls = 0usize;
    let mut count = |_: &CollectedFile, _: &str| {
        calls += 1;
        Ok(())
    };
    let second = run_prepared(
        &cfg,
        &dest,
        &t,
        vec![prepared("p/f.jsonl.gz", "x\n", "s1")],
        &mut count,
    )
    .await
    .expect("second pass");
    assert_eq!(second.uploaded, 0);
    assert_eq!(second.skipped_unchanged, 1);
    assert_eq!(calls, 0, "no put, so no confirmation");
}

/// A hook that fails leaves the file out of the manifest, so the next pass
/// uploads it again and calls the hook again.
#[tokio::test]
async fn run_prepared_does_not_record_a_failed_confirmation() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let state = tempfile::tempdir().expect("tempdir");
    let dest = file_dest(dest_root.path()).await;
    let cfg = DrainConfig::new(state.path());
    let t = target();
    let mut refuse = |_: &CollectedFile, _: &str| Err("ledger unwritable".to_string());
    let first = run_prepared(
        &cfg,
        &dest,
        &t,
        vec![prepared("p/f.jsonl.gz", "x\n", "s1")],
        &mut refuse,
    )
    .await
    .expect("first pass");
    assert_eq!(first.errors.len(), 1, "the hook failure is reported");
    assert!(first.errors[0].1.contains("ledger unwritable"));

    let mut calls = 0usize;
    let mut count = |_: &CollectedFile, _: &str| {
        calls += 1;
        Ok(())
    };
    let second = run_prepared(
        &cfg,
        &dest,
        &t,
        vec![prepared("p/f.jsonl.gz", "x\n", "s1")],
        &mut count,
    )
    .await
    .expect("second pass");
    assert_eq!(second.uploaded, 1, "re-uploaded, not skipped");
    assert_eq!(calls, 1);
}
