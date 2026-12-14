//! Filter A: the review flags over a draft's text (#13525, design 3A).
//!
//! Why: the model cannot be held to "no commitment" by instruction, so a
//! deterministic check in code marks first-person promises, status claims,
//! deadlines and dates the source does not state. Flag-and-show (Architect
//! ruling): the text is never changed or withheld.
//! What: [`flags`] returns the marked spans of one draft's text.
//! Test: `super::super::tests::reply_drafts_tests::each_rule_flags_its_phrases`.

use serde::{Deserialize, Serialize};

use super::DraftFlag;

/// Why a span of a draft is flagged; sent as a snake_case string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlagRule {
    /// A first-person future or commitment verb: "I'll", "we will".
    Commitment,
    /// A claim about status: "on track", "done", "shipped".
    StatusClaim,
    /// A deadline phrase: "by Friday", "in two days", "tomorrow".
    Deadline,
    /// A date or time token the turn's source text does not carry.
    UnsourcedDate,
}

/// The review flags over `text`; `source` is the turn's source text, if any.
pub fn flags(text: &str, source: Option<&str>) -> Vec<DraftFlag> {
    // #13525: the rules land in the next commit; the corpus test is red until then.
    let _ = (text, source);
    Vec::new()
}
