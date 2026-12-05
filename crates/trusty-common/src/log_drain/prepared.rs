//! Upload bodies the caller built itself (#12739).
//!
//! Why: [`super::run_once`] reads its own sources through [`super::collect`],
//! which treats every file as line-oriented log text. `tm archive run` builds
//! its bodies from Claude transcripts — JSON filtered down to text blocks and
//! redacted by shape — and needs the same manifest skip, gzip and put without
//! the collector. It also needs a hook that runs only after the destination
//! confirmed a put, so it can record the upload in its own ledger.
//! What: [`gzip_body`] compresses a finished body; [`run_prepared`] loads the
//! manifest, uploads each [`CollectedFile`] the manifest does not already hold,
//! calls the confirmation hook after each successful put, and saves the
//! manifest. [`upload_batch`] is the per-file loop `run_once` shares.
//! Test: `run_prepared_uploads_and_confirms_each_put`,
//! `run_prepared_skips_an_unchanged_file`,
//! `run_prepared_does_not_record_a_failed_confirmation` (`prepared_tests.rs`).

use std::io::Write;

use bytes::Bytes;

use super::{
    CollectedFile, DrainConfig, DrainError, DrainManifest, DrainReport, DrainTarget,
    LogDestination, ManifestEntry, PutMeta, StatDecision,
};

/// Called once per file, after the destination confirmed its put.
///
/// Receives the file and the destination-relative key it was written under.
/// An `Err` keeps the file out of the manifest, so the next pass uploads it
/// again and calls the hook again.
pub type ConfirmHook<'a> = dyn FnMut(&CollectedFile, &str) -> Result<(), String> + Send + 'a;

/// Gzip a finished upload body.
///
/// Why: a caller of [`run_prepared`] builds its body in memory; the object
/// must carry the same encoding [`PutMeta::gzipped_text`] declares.
/// What: default-level gzip of `plain`.
/// Test: `tests::run_prepared_uploads_and_confirms_each_put`.
///
/// # Errors
/// An IO error from the encoder. Writing to a `Vec` does not fail in practice.
pub fn gzip_body(plain: &[u8]) -> std::io::Result<Bytes> {
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(plain)?;
    Ok(Bytes::from(encoder.finish()?))
}

/// Upload caller-built files once, skipping what the manifest already holds.
///
/// Why: see the module docs.
/// What: validates `target`, loads the manifest the way [`super::run_once`]
/// does, runs [`upload_batch`], and saves the manifest when it changed. The
/// manifest identity of each file is its `relative_key`; its digest is the
/// caller's `sha256_plaintext`, so a caller that hashes the SOURCE bytes gets
/// a skip exactly when the source is unchanged.
/// Test: `tests::run_prepared_uploads_and_confirms_each_put`,
/// `tests::run_prepared_skips_an_unchanged_file`.
///
/// # Errors
/// - [`DrainError::MissingIdentity`] when `target` has an empty component.
/// - [`DrainError::Transport`] when the manifest could not be read or written.
///   A per-file failure is collected in [`DrainReport::errors`], not raised.
pub async fn run_prepared(
    cfg: &DrainConfig,
    dest: &dyn LogDestination,
    target: &DrainTarget,
    files: Vec<CollectedFile>,
    on_confirmed: &mut ConfirmHook<'_>,
) -> Result<DrainReport, DrainError> {
    target.validate()?;
    let manifest_key = target.manifest_key();
    let cache_key = target.cache_key();
    let (mut manifest, _origin) =
        DrainManifest::load_with_origin(dest, &cfg.state_dir, &manifest_key, &cache_key).await?;

    let now = chrono::Utc::now().to_rfc3339();
    let mut report = DrainReport::default();
    let dirty = upload_batch(
        &mut manifest,
        dest,
        target,
        files,
        &now,
        &mut report,
        on_confirmed,
    )
    .await;
    if dirty {
        manifest
            .save(dest, &cfg.state_dir, &manifest_key, &cache_key)
            .await?;
    }
    Ok(report)
}

/// Upload each file the manifest does not hold; return whether it changed.
///
/// Why: one loop for [`super::run_once`] and [`run_prepared`], so the skip
/// rules cannot drift between them.
/// What: drops a stale skip record; skips on the stat fast path or a matching
/// SHA-256; otherwise puts the body. After a confirmed put it calls
/// `on_confirmed`, and records the manifest entry only when the hook returns
/// `Ok`. A put or hook failure lands in `report.errors` and the batch goes on.
/// Test: `super::tests::run_once_end_to_end`,
/// `tests::run_prepared_does_not_record_a_failed_confirmation`.
pub(super) async fn upload_batch(
    manifest: &mut DrainManifest,
    dest: &dyn LogDestination,
    target: &DrainTarget,
    files: Vec<CollectedFile>,
    now: &str,
    report: &mut DrainReport,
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

        let key = target.object_key(&file.relative_key);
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
