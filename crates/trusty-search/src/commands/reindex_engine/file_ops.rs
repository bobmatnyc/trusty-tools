//! Single-file and directory `add` indexing helpers.
//!
//! Why: `add_path` and the doctor auto-repair path need to push individual
//! files to the daemon without driving a full reindex pipeline; co-locating
//! the per-file call here keeps the reindex driver focused on the event loop.
//! What: `index_single_file` sends one file as `search.index.file.put` over the
//! daemon socket (#9214); `add_path` fans a directory out into per-file
//! `index_single_file` calls (or indexes a single file directly).
//! Test: `a_single_file_is_sent_as_file_put`.

use crate::commands::daemon_rpc::rpc_error;
use anyhow::Result;
use colored::Colorize;
use trusty_search::service::daemon_client::DaemonClient;
use trusty_search::service::rpc::writes::METHOD_INDEX_FILE_PUT;

/// Index a single file via the daemon's `search.index.file.put` method.
///
/// Why: factored out of `main.rs` so `add_path` and other callers can reuse
/// the single-file indexing path without duplicating the call.
/// What: reads the file from disk and sends its content to the daemon. `false`
/// when the index config excludes the file (#14185); an error when the daemon
/// refuses it for another reason or cannot be reached.
/// Test: `a_single_file_is_sent_as_file_put`,
/// `add_on_a_directory_skips_an_excluded_file_14185`.
pub async fn index_single_file(
    client: &DaemonClient,
    index_id: &str,
    file: &std::path::Path,
) -> Result<bool> {
    let content = tokio::fs::read_to_string(file)
        .await
        .map_err(|e| anyhow::anyhow!("read {}: {e}", file.display()))?;
    let params = serde_json::json!({
        "index_id": index_id,
        "body": { "path": file.display().to_string(), "content": content },
    });
    match client.call(METHOD_INDEX_FILE_PUT, params).await {
        Ok(_) => Ok(true),
        Err(e)
            if e.message()
                .unwrap_or_default()
                .starts_with("index_file_excluded") =>
        {
            Ok(false)
        }
        Err(e) => Err(rpc_error(e)),
    }
}

/// Handle `trusty-search add <path>`: a single file goes to `index-file`;
/// a directory walks `walk_source_files` and indexes every match.
///
/// Why: the `add` subcommand is a convenience wrapper for one-off file
/// indexing without a full reindex. A directory path fans out into per-file
/// `index_single_file` calls rather than a full reindex pipeline.
/// What: calls `index_single_file` for a file path; walks + indexes every
/// source file under a directory path. The caller has already started the
/// daemon; this resolves its socket. #14185: a directory with any refused file
/// is an `Err`, after every file was tried; a file the index config excludes is
/// skipped, not refused.
/// Test: `add_on_a_directory_fails_when_a_file_is_refused_14185`,
/// `add_on_a_directory_skips_an_excluded_file_14185`.
pub async fn add_path(index_id: &str, path: &std::path::Path) -> Result<()> {
    add_path_on(&DaemonClient::resolve()?, index_id, path).await
}

/// [`add_path`] against an explicit client.
pub(super) async fn add_path_on(
    client: &DaemonClient,
    index_id: &str,
    path: &std::path::Path,
) -> Result<()> {
    if path.is_dir() {
        let walk = crate::service::walker::walk_source_files(path);
        println!(
            "{} [{}] indexing {} files under {}",
            "\u{2192}".cyan(),
            index_id,
            walk.files.len(),
            path.display()
        );
        let mut ok = 0usize;
        let mut skipped = 0usize;
        let mut err = 0usize;
        for f in &walk.files {
            match index_single_file(client, index_id, f).await {
                Ok(true) => ok += 1,
                Ok(false) => skipped += 1,
                Err(e) => {
                    eprintln!("  {} {}: {e}", "\u{26a0}".yellow(), f.display());
                    err += 1;
                }
            }
        }
        // #14185: a refused file is a failed command, not a count in a success line.
        anyhow::ensure!(
            err == 0,
            "{err} of {} files were not indexed; see the errors above",
            walk.files.len()
        );
        println!(
            "{} indexed {ok} files, skipped {skipped} the index excludes",
            "\u{2713}".green()
        );
        Ok(())
    } else {
        let indexed = index_single_file(client, index_id, path).await?;
        anyhow::ensure!(indexed, "the index config excludes {}", path.display());
        println!("{} [{}] {}", "\u{2192}".cyan(), index_id, path.display());
        Ok(())
    }
}
