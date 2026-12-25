//! Exact lookup: find the memory that holds the number or name asked for
//! (#14232).
//!
//! Why: the embedding of a long drawer says little about one number in it, so
//! a question for `#5290` often misses the only drawer that holds it.
//! What: [`question`] reads the literals of a question, [`scan`] reads every
//! live drawer in scope for them, [`lookup`] scores what it finds, [`place`]
//! keeps a place for each literal, and [`report`] says what was checked.
//! [`surface`] serves the callers that rank for themselves.
//! [`recall`] holds the public functions and [`switch`] the switch, off by
//! default.
//! Test: the `*_tests` modules beside each file.

mod literal;
mod lookup;
mod matcher;
mod note;
mod number;
mod palaces;
mod place;
mod question;
mod recall;
mod report;
mod scan;
#[cfg(feature = "server")]
mod surface;
mod switch;

#[cfg(test)]
mod failure_tests;
#[cfg(test)]
mod name_tests;
#[cfg(test)]
mod palaces_tests;
#[cfg(test)]
mod recall_tests;
#[cfg(test)]
mod rule_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod support;

pub(super) use palaces::across_palaces;
pub use palaces::{CheckedPalaces, recall_with_report_across_palaces};
pub use recall::{
    CheckedRecall, ExactMatch, RecallHit, RecallRequest, exact_literals, recall_with_report,
};
pub(super) use recall::{recall_checked, recall_listed};
pub use report::{
    LiteralCount, PalaceTextSearch, TextIndexReport, TextIndexState, TextSearchReason,
    TextSearchReport, TextSearchState,
};
pub use scan::MatchedIn;
#[cfg(feature = "server")]
pub(crate) use surface::{
    ExactContext, ExactPalaces, SurfaceQuery, recall_window, recall_window_cold,
    recall_window_pooled, recall_windows_across,
};
pub use switch::EXACT_LOOKUP_ENV;
pub(super) use switch::switch_from_env;
#[cfg(feature = "server")]
pub(crate) use {matcher::locate, note::recount_shown, switch::exact_lookup_configured};
