//! What one search hands back to its caller.
//!
//! Why: split out of `search/mod.rs` to keep that file under the line cap
//! (#14194).
//! What: [`SearchOutcome`].
//! Test: `service::server::tests_search`.

use super::drops::SearchDrops;
use super::exact::ExactMatchReport;
use super::timings::SearchTimings;
use crate::core::indexer::CodeChunk;

/// Everything one search produced: the page, the drop tally, and the
/// exact-match verdict.
///
/// Why: `search_with_drops` returned a 2-tuple, and #7675 adds a third piece of
/// per-query accounting the response `meta` block has to carry. A named struct
/// keeps the next addition from widening the tuple again.
/// What: the materialised results, the [`SearchDrops`] tally, and the
/// [`ExactMatchReport`] saying whether a literal floor decided the top hit.
/// Test: `search_meta_reports_the_exact_match_floor` in
/// `service::server::tests_search`.
#[derive(Debug)]
#[non_exhaustive]
pub struct SearchOutcome {
    /// The ranked page, already filtered and truncated to `top_k`.
    pub results: Vec<CodeChunk>,
    /// How many candidates were retrieved and then discarded, per site.
    pub dropped: SearchDrops,
    /// Whether an exact-match floor applied, and to which literal (#7675).
    pub exact_match: ExactMatchReport,
    /// #14194: Tantivy gave this query no answer, or one with older words.
    pub word_lane_degraded: bool,
    /// #8348: the query embed failed and the vector lane was skipped; the
    /// embedder's error text. `None` when the lane ran or was never asked for.
    pub vector_lane_error: Option<String>,
    /// #10195: milliseconds per stage, for the search log line and `meta`.
    pub timings: SearchTimings,
}
