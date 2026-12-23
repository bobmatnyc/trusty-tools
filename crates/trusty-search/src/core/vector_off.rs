//! Whether an index's configuration leaves its vector lane off (#13424).
//!
//! Why: the daemon's `503 vector_unavailable`, the `meta` block of an unpinned
//! search, and the MCP and CLI readiness check each tell a caller to wait or to
//! change the configuration. One rule keeps the three answers the same.
//! What: [`vector_off_remedy`] is the rule and the remedy text.
//! Test: `tests` below.

use crate::core::registry::StageStatus;

/// `PATCH .../config` cannot undo this setting: it carries `lexical_only` over
/// unchanged, and `{"vector": true}` starts nothing on a `Skipped` stage.
const LEXICAL_ONLY_REMEDY: &str = "this index was registered with lexical_only, which leaves out \
     its vectors — delete it, register it again without lexical_only and reindex it, or use the \
     lexical lane";

const SKIP_VECTOR_REMEDY: &str = "this index was built with the vector component disabled — \
     enable it with PATCH /indexes/{id}/config {\"vector\": true}, or use the lexical lane";

/// The way out when configuration keeps the vector lane off, else `None`.
///
/// Why: a caller that waits for a stage nothing will build never ends (#13424).
/// What: `None` while the semantic stage is `InProgress`, whatever the flags
/// say: a pass is running, and a `PATCH {vector: true}` shows that stage before
/// it registers the handle with the new flag. `None` for a `Ready` stage unless
/// `skip_vector` is set. Otherwise the remedy of the flag that is set;
/// `lexical_only` wins, because clearing `skip_vector` alone does not undo it.
/// `None` with neither flag set: such a stage, `Skipped` included, can clear.
/// Test: `configuration_keeps_the_lane_off_only_while_no_pass_runs`.
pub fn vector_off_remedy(
    lexical_only: bool,
    skip_vector: bool,
    semantic: StageStatus,
) -> Option<&'static str> {
    match semantic {
        StageStatus::InProgress => None,
        StageStatus::Ready if !skip_vector => None,
        _ if lexical_only => Some(LEXICAL_ONLY_REMEDY),
        _ if skip_vector => Some(SKIP_VECTOR_REMEDY),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every stage against every flag pair.
    #[test]
    fn configuration_keeps_the_lane_off_only_while_no_pass_runs() {
        use StageStatus::{Failed, InProgress, Pending, Ready, Skipped};
        let (lexical, skip) = (Some(LEXICAL_ONLY_REMEDY), Some(SKIP_VECTOR_REMEDY));
        for stage in [Pending, Failed, Skipped] {
            assert_eq!(vector_off_remedy(false, false, stage), None, "{stage:?}");
            assert_eq!(vector_off_remedy(true, false, stage), lexical, "{stage:?}");
            assert_eq!(vector_off_remedy(false, true, stage), skip, "{stage:?}");
            assert_eq!(vector_off_remedy(true, true, stage), lexical, "{stage:?}");
        }
        for (lexical_only, skip_vector) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let remedy = vector_off_remedy(lexical_only, skip_vector, InProgress);
            assert_eq!(remedy, None, "{lexical_only} {skip_vector}");
        }
        assert_eq!(vector_off_remedy(false, false, Ready), None);
        assert_eq!(vector_off_remedy(true, false, Ready), None);
        assert_eq!(vector_off_remedy(false, true, Ready), skip);
    }
}
