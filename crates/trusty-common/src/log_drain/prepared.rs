//! Upload bodies the caller built itself, against a local manifest (#12739).
//!
//! Why: [`super::run_once`] reads its own sources through [`super::collect`],
//! which treats every file as line-oriented log text. `tm archive run` builds
//! its bodies from Claude transcripts — JSON filtered down to text blocks and
//! redacted by shape — and needs the same manifest skip, gzip and put without
//! the collector. Two more needs differ from `run_once`:
//! - The archive's uploader may hold `s3:PutObject` only, so the manifest is
//!   kept LOCALLY and is authoritative; nothing here ever reads the bucket.
//! - The archive must stat-check a file against the manifest before it reads
//!   it, so the caller owns the manifest for the whole run and names each
//!   object's key itself (the manifest identity is a stable source id; the
//!   object key carries a date only known after the read).
//!
//! What: [`load_local_manifest`] / [`save_local_manifest`] read and write the
//! local manifest file; [`upload_prepared`] uploads each [`CollectedFile`] the
//! manifest does not already hold, calls the confirmation hook after each
//! successful put, and records the entry only when the hook accepts.
//! [`upload_batch`] is the per-file loop `run_once` shares. [`gzip_body`]
//! compresses a finished body.
//! Test: `prepared_tests.rs`.

use std::io::Write;
use std::path::Path;

use bytes::Bytes;

use super::{
    CollectedFile, DrainError, DrainManifest, DrainReport, LogDestination, ManifestEntry, PutMeta,
    StatDecision,
};

/// Called once per file, after the destination confirmed its put.
///
/// Receives the file and the destination key it was written under. An `Err`
/// keeps the file out of the manifest, so the next pass uploads it again and
/// calls the hook again.
pub type ConfirmHook<'a> = dyn FnMut(&CollectedFile, &str) -> Result<(), String> + Send + 'a;

/// Names the destination key a file is put under.
pub type ObjectKey<'a> = dyn Fn(&CollectedFile) -> String + Sync + 'a;

/// Gzip a finished upload body.
///
/// Why: a caller of [`upload_prepared`] builds its body in memory; the object
/// must carry the same encoding [`PutMeta::gzipped_text`] declares.
/// What: default-level gzip of `plain`.
/// Test: `tests::upload_prepared_puts_confirms_and_records`.
///
/// # Errors
/// An IO error from the encoder. Writing to a `Vec` does not fail in practice.
pub fn gzip_body(plain: &[u8]) -> std::io::Result<Bytes> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(plain)?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Read the local manifest at `path`.
///
/// Why: the local copy is the authority for a write-only uploader; see the
/// module docs.
/// What: a missing file is an empty manifest. An unreadable or undecodable
/// file is also treated as empty, with a warning: re-uploading is strictly
/// safer than skipping a file that was never uploaded.
/// Test: `tests::local_manifest_round_trips_and_tolerates_corruption`.
pub fn load_local_manifest(path: &Path) -> DrainManifest {
    match std::fs::read(path) {
        Ok(raw) => DrainManifest::decode(&raw).unwrap_or_else(|reason| {
            tracing::warn!(
                path = %path.display(),
                %reason,
                "archive manifest is undecodable; treating it as empty and re-uploading"
            );
            DrainManifest::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => DrainManifest::default(),
        Err(e) => {
            tracing::warn!(
                path = %path.display(),
                error = %e,
                "archive manifest is unreadable; treating it as empty and re-uploading"
            );
            DrainManifest::default()
        }
    }
}

/// Write the local manifest to `path` atomically.
///
/// What: creates the parent at mode 0700, writes a sibling temp file, and
/// renames it over `path`, so a crash leaves the old or the new copy, never a
/// torn one.
/// Test: `tests::local_manifest_round_trips_and_tolerates_corruption`.
///
/// # Errors
/// [`DrainError::Io`] when the directory, the temp file or the rename fails;
/// [`DrainError::Manifest`] when serialisation fails.
pub fn save_local_manifest(path: &Path, manifest: &DrainManifest) -> Result<(), DrainError> {
    let io = |source: std::io::Error| DrainError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        crate::private_dir::ensure_private_dir(parent, crate::private_dir::PRIVATE_DIR_MODE)
            .map_err(|e| io(std::io::Error::other(e.to_string())))?;
    }
    let body = serde_json::to_vec_pretty(manifest).map_err(|e| DrainError::Manifest {
        key: path.display().to_string(),
        reason: format!("could not serialise: {e}"),
    })?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, body).map_err(io)?;
    std::fs::rename(&tmp, path).map_err(io)
}

/// Upload each file the manifest does not hold; report what happened.
///
/// Why: see the module docs.
/// What: runs [`upload_batch`] with `object_key` naming each put. The second
/// element says whether `manifest` changed, so the caller saves only then.
/// The manifest identity of each file is its `relative_key`; its digest is
/// the caller's `sha256_plaintext`.
/// Test: `tests::upload_prepared_puts_confirms_and_records`,
/// `tests::upload_prepared_skips_an_unchanged_file`,
/// `tests::upload_prepared_does_not_record_a_failed_confirmation`,
/// `tests::upload_prepared_never_reads_the_destination`.
pub async fn upload_prepared(
    manifest: &mut DrainManifest,
    dest: &dyn LogDestination,
    files: Vec<CollectedFile>,
    object_key: &ObjectKey<'_>,
    on_confirmed: &mut ConfirmHook<'_>,
) -> (DrainReport, bool) {
    let now = chrono::Utc::now().to_rfc3339();
    let mut report = DrainReport::default();
    let dirty = upload_batch(
        manifest,
        dest,
        files,
        &now,
        &mut report,
        object_key,
        on_confirmed,
    )
    .await;
    (report, dirty)
}

/// Upload each file the manifest does not hold; return whether it changed.
///
/// Why: one loop for [`super::run_once`] and [`upload_prepared`], so the skip
/// rules cannot drift between them.
/// What: drops a stale skip record; skips on the stat fast path or a matching
/// SHA-256; otherwise puts the body under `object_key(file)`. After a
/// confirmed put it calls `on_confirmed`, and records the manifest entry only
/// when the hook returns `Ok`. A put or hook failure lands in
/// `report.errors` and the batch goes on.
/// Test: `super::tests::run_once_end_to_end`,
/// `tests::upload_prepared_does_not_record_a_failed_confirmation`.
pub(super) async fn upload_batch(
    manifest: &mut DrainManifest,
    dest: &dyn LogDestination,
    files: Vec<CollectedFile>,
    now: &str,
    report: &mut DrainReport,
    object_key: &ObjectKey<'_>,
    on_confirmed: &mut ConfirmHook<'_>,
) -> bool {
    let mut dirty = false;
    for file in files {
        // A file the pass CAN read has no business carrying a skip record —
        // raising a bound, or a rotation that shrank it, makes it drainable.
        if manifest.forget_skip(&file.relative_key) {
            dirty = true;
        }

        // Fast path: stat alone says nothing changed, so never compare digests.
        if manifest.decide(&file.relative_key, file.plaintext_len, file.mtime_unix)
            == StatDecision::SkipUnchanged
        {
            report.skipped_unchanged += 1;
            continue;
        }

        // Slow path: the stat moved. SHA-256 decides, and it wins over mtime —
        // identical bytes are never re-uploaded just because a timestamp moved.
        if manifest.digest_matches(&file.relative_key, &file.sha256_plaintext) {
            report.skipped_unchanged += 1;
            manifest.record(entry_for(&file, now));
            dirty = true;
            continue;
        }

        let key = object_key(&file);
        let wire_len = file.body.len() as u64;
        match dest
            .put(&key, file.body.clone(), PutMeta::gzipped_text())
            .await
        {
            Ok(()) => {
                report.uploaded += 1;
                report.bytes_plain += file.plaintext_len;
                report.bytes_wire += wire_len;
                // #12739: the hook runs only after the put is confirmed, and a
                // failed hook keeps the file out of the manifest so it retries.
                match on_confirmed(&file, &key) {
                    Ok(()) => {
                        manifest.record(entry_for(&file, now));
                        dirty = true;
                    }
                    Err(e) => report
                        .errors
                        .push((key, format!("uploaded, but confirmation failed: {e}"))),
                }
            }
            Err(e) => report.errors.push((key, e.to_string())),
        }
    }
    dirty
}

/// Build the manifest entry recording one uploaded file.
fn entry_for(file: &CollectedFile, uploaded_at: &str) -> ManifestEntry {
    ManifestEntry {
        relative_file: file.relative_key.clone(),
        size: file.plaintext_len,
        mtime_unix: file.mtime_unix,
        sha256: file.sha256_plaintext.clone(),
        uploaded_at: uploaded_at.to_string(),
    }
}

#[cfg(test)]
#[path = "prepared_tests.rs"]
mod tests;
