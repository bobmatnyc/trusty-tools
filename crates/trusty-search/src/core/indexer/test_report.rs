//! Dated test reports count half for conceptual queries (#12809).
//!
//! Why: a dated file in a test-report folder records one run. It repeats that
//! run's queries, names and errors, so it matches them strongly without
//! explaining them, and it pushed source files and guides off the page.
//! What: the definition of a test report, its score factor, the archive factor
//! that meets it, and the process-wide folder list from
//! `[search].test_report_dirs`. The rule reads the stored path only, so an
//! existing index needs no reindex.
//! Test: `test_report_tests.rs`; the setting's parser in `service::config`.

use std::borrow::Cow;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use arc_swap::ArcSwap;

use super::archive::{self, MarkerCache};
use super::{docs_penalty, CodeChunk, CodeIndexer, SearchMode};
use crate::core::classifier::QueryIntent;
use crate::core::index_roots::{additional_root_slot, strip_root};
use crate::core::profile::DOC_EXTENSIONS;

/// Score factor of a test report; the same as a document's in a definition
/// query.
pub(crate) const REPORT_FACTOR: f32 = 0.5;

/// Folder names that mark test output when the setting is absent.
const DEFAULT_DIRS: [&str; 3] = ["regression-testing", "test-reports", "test-results"];

/// Length of a `YYYY-MM-DD` date.
const DATE_LEN: usize = 10;

/// The checked folder names of `[search].test_report_dirs`.
///
/// What: names in the compared form (ASCII lowercase, `_` as `-`). An empty
/// list matches nothing, which switches the rule off.
/// Test: `folder_names_match_whole_at_any_depth_ignoring_case_and_underscore`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReportDirs(Vec<String>);

impl Default for ReportDirs {
    fn default() -> Self {
        Self(DEFAULT_DIRS.iter().map(|d| normalize(d)).collect())
    }
}

impl ReportDirs {
    /// The list for `names`, or `None` when one of them is no folder name.
    ///
    /// What: refuses an empty or blank entry, `.`, `..`, and any entry with
    /// `/`, `\` or `*`: none of them can ever equal a folder on a path.
    /// Test: `an_invalid_test_report_dirs_refuses_to_start`.
    pub(crate) fn checked(names: &[&str]) -> Option<Self> {
        let valid = |n: &str| {
            !n.trim().is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '*'])
        };
        names
            .iter()
            .all(|n| valid(n))
            .then(|| Self(names.iter().map(|n| normalize(n)).collect()))
    }

    /// Whether the root-relative path `rel` names a test report.
    ///
    /// What: all three must hold: a folder on the path equals a listed name,
    /// the file name holds a date, and the extension is a prose one.
    /// Test: `each_condition_alone_is_not_enough`,
    /// `the_repository_reports_match_and_its_undated_documents_do_not`.
    pub(crate) fn is_report(&self, rel: &str) -> bool {
        let Some((folders, name)) = rel.rsplit_once('/') else {
            return false;
        };
        let prose = Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| DOC_EXTENSIONS.iter().any(|d| d.eq_ignore_ascii_case(e)));
        prose
            && has_date(name)
            && folders
                .split('/')
                .any(|folder| self.0.contains(&normalize(folder)))
    }
}

/// The form folder names are compared in.
fn normalize(folder: &str) -> String {
    folder.to_ascii_lowercase().replace('_', "-")
}

/// Whether `name` holds `YYYY-MM-DD` (1900-2099, month 01-12, day 01-31) with
/// no digit directly before or after it.
///
/// Why: by hand, because the `regex` crate has no look-around.
/// Test: `a_date_needs_valid_parts_and_no_digit_beside_it`.
fn has_date(name: &str) -> bool {
    let bytes = name.as_bytes();
    let digit_at = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    bytes.windows(DATE_LEN).enumerate().any(|(start, w)| {
        let two = |i: usize| match (w[i], w[i + 1]) {
            (a @ b'0'..=b'9', b @ b'0'..=b'9') => Some((a - b'0') * 10 + (b - b'0')),
            _ => None,
        };
        matches!(two(0), Some(19 | 20))
            && two(2).is_some()
            && w[4] == b'-'
            && matches!(two(5), Some(1..=12))
            && w[7] == b'-'
            && matches!(two(8), Some(1..=31))
            && !(start > 0 && digit_at(start - 1))
            && !digit_at(start + DATE_LEN)
    })
}

/// The daemon's folder list. Holds the default until [`install_dirs`] runs, so
/// a library caller that loads no config still gets the rule.
static DIRS: LazyLock<ArcSwap<ReportDirs>> =
    LazyLock::new(|| ArcSwap::from_pointee(ReportDirs::default()));

/// Replace the process-wide folder list; the daemon calls it at start.
///
/// Test: `an_installed_list_replaces_the_default_and_an_empty_one_switches_off`.
pub(crate) fn install_dirs(dirs: ReportDirs) {
    DIRS.store(Arc::new(dirs));
}

/// The factor left for the archive step when a report already took
/// [`REPORT_FACTOR`]: the stronger of the two counts, not their product.
///
/// Test: `a_report_takes_the_stronger_of_report_and_archive_factor`.
fn archive_rest(archive_factor: f32) -> f32 {
    (archive_factor / REPORT_FACTOR).min(1.0)
}

impl CodeIndexer {
    /// Score factor for `stored` (a stored chunk path) from its file kind: the
    /// mode's document factor, times [`REPORT_FACTOR`] for a test report.
    ///
    /// Why: one call for `apply_score_adjustments`, which runs before the page
    /// is cut, so a file below a run of reports can still reach the page.
    /// Test: `only_conceptual_all_halves_a_report`,
    /// `a_source_below_a_page_of_reports_reaches_the_page`.
    pub(crate) fn document_multiplier(
        &self,
        stored: &str,
        intent: &QueryIntent,
        mode: SearchMode,
    ) -> f32 {
        let (document, _) = docs_penalty::doc_score_penalty(stored, mode);
        if self.report_rule_hits(stored, intent, mode) {
            document * REPORT_FACTOR
        } else {
            document
        }
    }

    /// [`archive::classify`] for a result row, reduced by what the report rule
    /// already took. The reason label is unchanged.
    ///
    /// Test: `a_report_takes_the_stronger_of_report_and_archive_factor`.
    pub(super) fn archive_multiplier(
        &self,
        chunk: &CodeChunk,
        intent: &QueryIntent,
        mode: SearchMode,
        markers: &mut MarkerCache,
    ) -> (f32, Option<String>) {
        let (factor, reason) =
            archive::classify(&self.root_path, &chunk.file, &chunk.content, markers);
        // `path` is the stored path `document_multiplier` saw; it is absent
        // only when that stored path is the absolute `file` itself.
        let stored = chunk.path.as_deref().unwrap_or(&chunk.file);
        if self.report_rule_hits(stored, intent, mode) {
            (archive_rest(factor), reason)
        } else {
            (factor, reason)
        }
    }

    /// Whether the report rule applies to `stored` for this query.
    ///
    /// What: intent `Conceptual` and effective mode `All` only; a caller that
    /// named `text` or `data` asked for documents or data.
    /// Test: `only_conceptual_all_halves_a_report`.
    fn report_rule_hits(&self, stored: &str, intent: &QueryIntent, mode: SearchMode) -> bool {
        matches!(intent, QueryIntent::Conceptual)
            && matches!(mode, SearchMode::All)
            && self
                .below_root(stored)
                .is_some_and(|rel| DIRS.load().is_report(&rel))
    }

    /// `stored` without its index root, so folders above the root never count.
    ///
    /// What: drops the `@root<n>` marker of an additional root (#7434). An
    /// absolute path (written before #402) is cut at the deepest root holding
    /// it; `None` when it lies under no root.
    /// Test: `folders_above_the_index_root_never_count`.
    fn below_root<'a>(&self, stored: &'a str) -> Option<Cow<'a, str>> {
        let path = Path::new(stored);
        if path.is_absolute() {
            return std::iter::once(&self.root_path)
                .chain(&self.additional_roots)
                .filter_map(|root| strip_root(root, path))
                .min_by_key(|rel| rel.components().count())
                .map(|rel| Cow::Owned(rel.to_string_lossy().into_owned()));
        }
        let rel = match stored.split_once('/') {
            Some((head, rest))
                if additional_root_slot(head, self.additional_roots.len()).is_some() =>
            {
                rest
            }
            _ => stored,
        };
        Some(Cow::Borrowed(rel))
    }
}

#[cfg(test)]
#[path = "test_report_tests.rs"]
mod tests;
