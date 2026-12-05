//! Coverage for [`super::upload_prepared`], the local manifest and
//! [`super::gzip_body`] (#12739).
//!
//! Every test uses a real `file://` destination over a temp dir.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

use bytes::Bytes;

use super::super::{
    CollectedFile, DestinationUri, DrainError, DrainManifest, LogDestination, ObjectMeta,
    ObjectStoreDestination, PutMeta,
};
use super::{gzip_body, load_local_manifest, save_local_manifest, upload_prepared};

async fn file_dest(root: &Path) -> ObjectStoreDestination {
    let uri = DestinationUri::parse(&format!("file://{}", root.display())).expect("file uri");
    ObjectStoreDestination::connect(&uri)
        .await
        .expect("local destination connects")
}

/// The archive's key rule in miniature: a fixed prefix plus the relative key.
fn key_of(file: &CollectedFile) -> String {
    format!("v1/host-a/{}", file.relative_key)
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

/// Each put lands under the caller's key, the hook sees exactly those keys,
/// the manifest records both files, and the object gunzips back to the body.
#[tokio::test]
async fn upload_prepared_puts_confirms_and_records() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = file_dest(dest_root.path()).await;
    let mut manifest = DrainManifest::default();
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = Arc::clone(&seen);
    let mut hook = move |_: &CollectedFile, key: &str| {
        sink.lock().expect("lock").push(key.to_string());
        Ok(())
    };

    let files = vec![
        prepared("proj/a.jsonl", "{\"a\":1}\n", "aaa"),
        prepared("proj/b.jsonl", "{\"b\":2}\n", "bbb"),
    ];
    let (report, dirty) = upload_prepared(&mut manifest, &dest, files, &key_of, &mut hook).await;

    assert_eq!(report.uploaded, 2);
    assert!(dirty);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(manifest.digest_matches("proj/a.jsonl", "aaa"));
    let keys = seen.lock().expect("lock").clone();
    assert_eq!(
        keys,
        vec![
            "v1/host-a/proj/a.jsonl".to_string(),
            "v1/host-a/proj/b.jsonl".to_string(),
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
async fn upload_prepared_skips_an_unchanged_file() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = file_dest(dest_root.path()).await;
    let mut manifest = DrainManifest::default();
    let mut accept = |_: &CollectedFile, _: &str| Ok(());
    let files = vec![prepared("p/f.jsonl", "x\n", "s1")];
    let (first, _) = upload_prepared(&mut manifest, &dest, files, &key_of, &mut accept).await;
    assert_eq!(first.uploaded, 1);

    let mut calls = 0usize;
    let mut count = |_: &CollectedFile, _: &str| {
        calls += 1;
        Ok(())
    };
    let files = vec![prepared("p/f.jsonl", "x\n", "s1")];
    let (second, dirty) = upload_prepared(&mut manifest, &dest, files, &key_of, &mut count).await;
    assert_eq!(second.uploaded, 0);
    assert_eq!(second.skipped_unchanged, 1);
    assert!(!dirty);
    assert_eq!(calls, 0, "no put, so no confirmation");
}

/// A hook that fails leaves the file out of the manifest, so the next pass
/// uploads it again and calls the hook again.
#[tokio::test]
async fn upload_prepared_does_not_record_a_failed_confirmation() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = file_dest(dest_root.path()).await;
    let mut manifest = DrainManifest::default();
    let mut refuse = |_: &CollectedFile, _: &str| Err("ledger unwritable".to_string());
    let files = vec![prepared("p/f.jsonl", "x\n", "s1")];
    let (first, _) = upload_prepared(&mut manifest, &dest, files, &key_of, &mut refuse).await;
    assert_eq!(first.errors.len(), 1, "the hook failure is reported");
    assert!(first.errors[0].1.contains("ledger unwritable"));

    let mut calls = 0usize;
    let mut count = |_: &CollectedFile, _: &str| {
        calls += 1;
        Ok(())
    };
    let files = vec![prepared("p/f.jsonl", "x\n", "s1")];
    let (second, _) = upload_prepared(&mut manifest, &dest, files, &key_of, &mut count).await;
    assert_eq!(second.uploaded, 1, "re-uploaded, not skipped");
    assert_eq!(calls, 1);
}

/// A destination that refuses every read, as an `s3:PutObject`-only role does.
// `LogDestination` requires `Debug`.
#[derive(Debug)]
struct PutOnly {
    inner: ObjectStoreDestination,
}

fn denied(op: &str, key: &str) -> DrainError {
    DrainError::Manifest {
        key: key.to_string(),
        reason: format!("AccessDenied: {op} is not allowed"),
    }
}

#[async_trait::async_trait]
impl LogDestination for PutOnly {
    async fn put(&self, key: &str, body: Bytes, meta: PutMeta) -> Result<(), DrainError> {
        self.inner.put(key, body, meta).await
    }
    async fn head(&self, key: &str) -> Result<Option<ObjectMeta>, DrainError> {
        Err(denied("head", key))
    }
    async fn get(&self, key: &str) -> Result<Option<Bytes>, DrainError> {
        Err(denied("get", key))
    }
    async fn list(&self, prefix: &str) -> Result<Vec<ObjectMeta>, DrainError> {
        Err(denied("list", prefix))
    }
    async fn delete(&self, key: &str) -> Result<(), DrainError> {
        Err(denied("delete", key))
    }
    fn cache_namespace(&self) -> &str {
        self.inner.cache_namespace()
    }
}

/// F3: under a write-only uploader the upload and the confirmation still
/// happen, because nothing on this path reads the destination.
#[tokio::test]
async fn upload_prepared_never_reads_the_destination() {
    let dest_root = tempfile::tempdir().expect("tempdir");
    let dest = PutOnly {
        inner: file_dest(dest_root.path()).await,
    };
    let mut manifest = DrainManifest::default();
    let mut confirmed = 0usize;
    let mut hook = |_: &CollectedFile, _: &str| {
        confirmed += 1;
        Ok(())
    };
    let files = vec![prepared("p/f.jsonl", "x\n", "s1")];
    let (report, _) = upload_prepared(&mut manifest, &dest, files, &key_of, &mut hook).await;
    assert_eq!(report.uploaded, 1);
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(confirmed, 1);
}

/// The local manifest survives a save/load round trip; a missing file and a
/// corrupt one both load as empty, so the next pass re-uploads.
#[test]
fn local_manifest_round_trips_and_tolerates_corruption() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("state").join("manifest.json");
    assert!(
        load_local_manifest(&path).entries.is_empty(),
        "missing → empty"
    );

    let mut manifest = DrainManifest::default();
    manifest.record(super::entry_for(
        &prepared("p/f.jsonl", "x\n", "s1"),
        "2026-12-05T00:00:00Z",
    ));
    save_local_manifest(&path, &manifest).expect("save");
    assert!(load_local_manifest(&path).digest_matches("p/f.jsonl", "s1"));

    std::fs::write(&path, b"{ not json").expect("corrupt");
    assert!(
        load_local_manifest(&path).entries.is_empty(),
        "corrupt → empty"
    );
}
