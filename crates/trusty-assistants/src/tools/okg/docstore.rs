//! `okg_ingest_docstore` — point the KB at a directory of documents.
//!
//! Why: the simplest additive source. "Here is another folder of notes" must
//! append to the store without touching what any other source built, and
//! re-running over an unchanged folder must write nothing at all.
//! What: registers (or updates) a `doc_store` source under `source_id`, then
//! runs the in-crate scanner + ingest engine. Change detection is a SHA-256 of
//! each file's bytes, so an edit re-ingests and a moved-but-identical file is
//! still a new item (its path is its identity). Deletions are surfaced, and
//! optionally tombstoned, never silently dropped.
//! Test: `super::tests::docstore_tool_ingests_and_is_idempotent`.

use crate::kb::okg::registry::{Locator, SourceSpec};
use async_trait::async_trait;
use serde_json::{Value, json};

use crate::tools::okg::{arg_str, now_iso, ok_json, require_str, resolve_store, with_root};
use crate::tools::traits::{ToolExecutor, ToolResult};

/// `okg_ingest_docstore` — ingest a directory of text documents into the OKG.
pub struct OkgIngestDocstoreTool;

impl OkgIngestDocstoreTool {
    /// Construct the tool. Performs no I/O.
    pub fn new() -> Self {
        Self
    }
}

impl Default for OkgIngestDocstoreTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl ToolExecutor for OkgIngestDocstoreTool {
    fn name(&self) -> &str {
        "okg_ingest_docstore"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "okg_ingest_docstore",
                "description": "Ingest a directory of text documents (md/txt/rst/csv/json/…) into the assistant's knowledge graph. Idempotent: unchanged files are skipped by content hash, edited files replace their prior entry, and deleted files are reported (or tombstoned). Additive: registering a new source_id never disturbs sources already ingested. Binary files are skipped and reported. Readable directories are limited to an operator-configured allow-list ([okg] docstore_roots, default $HOME); hidden paths such as ~/.ssh and ~/.aws are always refused.",
                "parameters": {
                    "type": "object",
                    "properties": with_root(json!({
                        "source_id": { "type": "string", "description": "Stable name for this doc store, e.g. 'ssd1-personal'. Re-using it updates that source in place; a new one appends." },
                        "path": { "type": "string", "description": "Directory to ingest. Required on first registration; omit to re-run an already-registered source." },
                        "collection": { "type": "string", "description": "KB collection to write into. Defaults to 'sources'." },
                        "extensions": { "type": "array", "items": { "type": "string" }, "description": "Extensions to accept (without dots). Omit for the built-in text set." },
                        "recursive": { "type": "boolean", "description": "Walk subdirectories. Default true." },
                        "tombstone_deleted": { "type": "boolean", "description": "Mark entities whose file disappeared with source_status=deleted (content preserved). Default false — deletions are reported instead." }
                    })),
                    "required": ["source_id"],
                    "additionalProperties": false
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        match run(&args).await {
            Ok(result) => result,
            Err(e) => ToolResult::err(format!("okg_ingest_docstore failed: {e}")),
        }
    }
}

/// The fallible body — any `Err` becomes an error result.
async fn run(args: &Value) -> anyhow::Result<ToolResult> {
    let store = resolve_store(args)?;
    ingest_into_store(args, store, &crate::tools::okg::docstore_policy()).await
}

/// The shared doc-store ingest over an already-resolved store.
///
/// Why: model tools resolve their store with `resolve_store` above; the
/// operator verb `ta okg ingest` (#12453) resolves an assistant's own
/// `<home>/okg` itself and calls this same engine.
/// What: registers or updates the source, walks it and ingests what changed.
/// An `exclude` array of name globs, which the model tool's schema does not
/// offer, prunes matching directories and files for this run only. The JSON
/// carries `source`, `ingest`, `scan` (file counts), `unreadable` (#12746:
/// each unreadable file's relative `path` and `reason`) and `index`. A non-empty
/// `exclude` on a source with `tombstone_deleted` on is refused before the
/// registry is written: excluded files are never observed, so the deletion
/// sweep would tombstone them.
/// Test: `super::tests::docstore_tool_ingests_and_is_idempotent`,
/// `super::tests::an_exclude_never_tombstones_skipped_files`,
/// `ingest_seeds_the_okg_then_reruns_with_nothing_new`,
/// `failed_and_unreadable_items_are_named_and_the_run_exits_3` (`tests/okg_ingest_cli.rs`).
pub(crate) async fn ingest_into_store(
    args: &Value,
    store: crate::kb::store::KbStore,
    policy: &trusty_okf::build::policy::DocStorePolicy,
) -> anyhow::Result<ToolResult> {
    let source_id = require_str(args, "source_id")?;
    let now = now_iso();

    // A path is required to register a NEW source, but omitting it on a re-run
    // is the normal "ingest whatever changed" call — so fall back to the
    // already-registered locator rather than erroring.
    let existing = store.okg_source(source_id).ok();
    let path = match (arg_str(args, "path"), &existing) {
        (Some(p), _) => p.to_string(),
        (None, Some(spec)) => match &spec.locator {
            Locator::DocStore { path, .. } => path.clone(),
            other => anyhow::bail!(
                "source {source_id} is a {} source, not a doc store",
                other.kind()
            ),
        },
        (None, None) => {
            anyhow::bail!("'path' is required when registering the new source {source_id:?}")
        }
    };
    // Confine the READ side before anything is registered, so a rejected path
    // never even reaches `registry.toml`. The engine re-checks this same policy
    // at scan time on every later run, so this is a fast, clear failure rather
    // than the only line of defence.
    let path = policy
        .permit(std::path::Path::new(&path))?
        .to_string_lossy()
        .to_string();

    let extensions: Vec<String> = args
        .get("extensions")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim_start_matches('.').to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    // Unspecified booleans inherit the registered source rather than silently
    // reverting to a default — re-running must not change a source's behaviour.
    let recursive = args
        .get("recursive")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| match existing.as_ref().map(|s| &s.locator) {
            Some(Locator::DocStore { recursive, .. }) => *recursive,
            _ => true,
        });
    let tombstone = args
        .get("tombstone_deleted")
        .and_then(Value::as_bool)
        .or_else(|| existing.as_ref().map(|s| s.tombstone_deleted))
        .unwrap_or(false);

    let mut spec = SourceSpec::new(
        source_id,
        arg_str(args, "collection").or_else(|| existing.as_ref().map(|s| s.collection.as_str())),
        Locator::DocStore {
            path,
            extensions,
            recursive,
        },
        &now,
    );
    spec.tombstone_deleted = tombstone;
    let exclude = string_list(args, "exclude");
    // #12453: a bad pattern is refused before the registry is written.
    trusty_okf::build::docstore::validate_excludes(&exclude)?;
    // See #12453: refuse, not a per-run sweep-off, so the registered flag is never rewritten.
    if tombstone && !exclude.is_empty() {
        anyhow::bail!(
            "source {source_id:?} has tombstone_deleted on, so an exclude would tombstone \
             the files it skips; run without exclude or turn tombstone_deleted off"
        );
    }
    let registered = store.okg_register_source(spec)?;
    let (report, scan, unreadable) =
        store.okg_ingest_docstore_excluding(&registered.id, policy, &now, &exclude)?;
    // Then make it findable. The tree write above is the durable record; this
    // step is fail-open but never silent — see `tools::okg::index_feed`.
    let spec = store.okg_source(&registered.id)?;
    let index =
        crate::tools::okg::index_feed::feed_bound_index(&store, &spec, arg_str(args, "agent"))
            .await;

    Ok(ok_json(&json!({
        "source": registered,
        "ingest": report,
        "scan": scan,
        "unreadable": unreadable,
        "index": index,
    })))
}

/// A string-array argument, or empty when absent.
fn string_list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}
