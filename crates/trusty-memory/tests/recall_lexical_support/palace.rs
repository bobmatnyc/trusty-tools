//! The recall-test palace: load it, open it, ask the real `memory_recall` (#14208).
//!
//! Why: the regression test and the benchmark must recall from the same kind
//! of palace, through the same product entry point.
//! Test: `tests/recall_exact_terms_14208.rs`, `tests/recall_lexical_harness.rs`.
#![allow(dead_code)] // each including binary uses a different subset

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use serde_json::json;
use trusty_memory::AppState;
use trusty_memory::bm25_backfill::backfill_state_palace;
use trusty_memory::bm25_lane::Bm25Lane;
use trusty_memory::engine::palace::{Drawer, DrawerType, PalaceId};
use trusty_memory::engine::retrieval::PalaceHandle;
use trusty_memory::engine::{SharedMemoryRecord, import_palace_records};
use trusty_memory::tools::dispatch_tool;
use uuid::Uuid;

use super::corpus::{Doc, text_key};

pub const PALACE: &str = "recall-lexical-bench";
/// Hits a caller asks for: `memory_recall`'s default.
pub const TOP_K: usize = 10;
/// Candidates the handler ranks before its cut (`ranking_window`: 2 x `top_k`).
pub const WINDOW: usize = 2 * TOP_K;
/// Drawers the vector lane fetches for one recall (`retrieve_l2`: 3 x window).
pub const CANDIDATES: usize = 3 * WINDOW;
/// Room every drawer is written to.
const ROOM: &str = "General";

/// An `AppState` with no rulings palaces and no text lane, whatever the env says.
pub fn state_at(root: &Path) -> AppState {
    AppState::new(root.to_path_buf()).with_rulings_palaces(Vec::new())
}

pub fn open(state: &AppState) -> Result<Arc<PalaceHandle>> {
    state
        .registry
        .open_palace(&state.data_root, &PalaceId::new(PALACE))
        .context("open the bench palace")
}

/// Create the palace and write every doc through `import_palace_records`.
///
/// Why: import embeds, chunks and stores as `memory_remember` does and keeps
/// `created_at`; it skips the per-write L1 snapshot rewrite and auto-KG
/// extraction, neither of which this recall reads.
/// What: errors unless every doc was inserted.
pub async fn load_palace(state: &AppState, docs: &[Doc]) -> Result<Arc<PalaceHandle>> {
    let handle = create_palace(state).await?;
    write_docs(&handle, docs).await?;
    Ok(handle)
}

pub async fn create_palace(state: &AppState) -> Result<Arc<PalaceHandle>> {
    let cwd = state.data_root.to_string_lossy().to_string();
    dispatch_tool(
        state,
        "palace_create",
        json!({ "name": PALACE, "force": true, "cwd": cwd }),
    )
    .await
    .context("palace_create")?;
    open(state)
}

pub async fn write_docs(handle: &PalaceHandle, docs: &[Doc]) -> Result<()> {
    let records: Vec<SharedMemoryRecord> = docs
        .iter()
        .map(|d| {
            let mut drawer = Drawer::new(Uuid::nil(), d.text.clone());
            drawer.created_at = d.created_at;
            // Weight 1.0 in `temporal_weight`, so no arm sees a demotion.
            drawer.drawer_type = DrawerType::AgentNote;
            SharedMemoryRecord::from_drawer(&drawer, ROOM)
        })
        .collect();
    let summary = import_palace_records(handle, &records)
        .await
        .context("import the corpus")?;
    ensure!(
        summary.inserted == docs.len(),
        "import stored {} of {} drawers",
        summary.inserted,
        docs.len()
    );
    Ok(())
}

/// `state` with the text lane on and every drawer of the palace indexed, as
/// the daemon's startup backfill leaves it.
///
/// What: errors unless the lane itself confirms that no drawer is missing.
pub async fn with_text_lane(state: AppState, handle: &PalaceHandle) -> Result<AppState> {
    let lane = Bm25Lane::new(state.data_root.clone());
    let state = state.with_bm25_lane(lane);
    let report = backfill_state_palace(&state, handle, PALACE, false).await;
    ensure!(
        report.fully_indexed(),
        "the text lane holds {} of {} drawers",
        report.indexed,
        report.drawers_total
    );
    Ok(state)
}

/// `(drawer id, score)` of a real `memory_recall` for `query`.
pub async fn real_memory_recall(state: &AppState, query: &str) -> Result<Vec<(Uuid, f64)>> {
    let out = dispatch_tool(
        state,
        "memory_recall",
        json!({ "palace": PALACE, "query": query, "top_k": TOP_K }),
    )
    .await
    .context("memory_recall")?;
    out["results"]
        .as_array()
        .context("memory_recall returned no results array")?
        .iter()
        .map(|r| {
            let id = r["drawer_id"]
                .as_str()
                .or_else(|| r["id"].as_str())
                .context("hit without an id")?;
            let score = r["score"].as_f64().context("hit without a score")?;
            Ok((Uuid::parse_str(id)?, score))
        })
        .collect()
}

/// Drawer id by [`text_key`].
pub fn ids_by_key(handle: &PalaceHandle) -> HashMap<String, Uuid> {
    handle
        .drawers
        .read()
        .iter()
        .map(|d| (text_key(d.content()), d.id))
        .collect()
}
