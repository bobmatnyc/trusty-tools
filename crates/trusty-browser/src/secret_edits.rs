//! Edits of a text, and one result laid over another (#13580; DOC-97 4.8.1).
//!
//! Why: two sets of rules each read the original text, so that no mask of one set changes what the
//! other finds. What: each finder answers its [`Edit`]s, [`Shown`] applies them pass by pass and
//! remembers which parts of the first text are still shown, and [`Shown::cover`] hides what a second
//! result of the same text hides. `extension/secret_text.js` (`edit`, `changes`, `cover`) mirrors it.
//! Every step is linear in the text and the edits. Test: this file's tests and
//! `the_shared_text_table_hides_each_listed_value` in `src/pages_netcap_text_tests.rs`.

use crate::pages_netcap_redact::MASK;

/// `text[from..to]` replaced: by [`MASK`], or by nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Edit {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) by: &'static str,
}

/// The [`Edit`] that masks `from..to`.
pub(crate) fn mask(from: usize, to: usize) -> Edit {
    Edit { from, to, by: MASK }
}

/// A part of the first text still shown: where it is in the result and in the text, and its length.
#[derive(Debug, Clone, Copy)]
struct Run {
    at: usize,
    sent: usize,
    len: usize,
}

/// A text after some passes.
#[derive(Debug, Clone)]
pub(crate) struct Shown {
    pub(crate) out: String,
    runs: Vec<Run>,
}

impl Shown {
    pub(crate) fn new(text: &str) -> Self {
        let len = text.len();
        Self {
            out: text.to_owned(),
            runs: vec![Run {
                at: 0,
                sent: 0,
                len,
            }],
        }
    }

    /// This result with `edits` of `out` applied, which are in order and apart.
    pub(crate) fn edit(&mut self, edits: &[Edit]) {
        if edits.is_empty() {
            return;
        }
        let (mut out, mut runs) = (String::with_capacity(self.out.len()), Vec::new());
        let (mut at, mut next) = (0, 0);
        let end = Edit {
            from: self.out.len(),
            to: self.out.len(),
            by: "",
        };
        for edit in edits.iter().chain([&end]) {
            while let Some(run) = self.runs.get(next).filter(|r| r.at < edit.from) {
                let (from, to) = (run.at.max(at), (run.at + run.len).min(edit.from));
                if to > from {
                    runs.push(Run {
                        at: out.len() + from - at,
                        sent: run.sent + from - run.at,
                        len: to - from,
                    });
                }
                if run.at + run.len > edit.from {
                    break;
                }
                next += 1;
            }
            out.push_str(&self.out[at..edit.from]);
            out.push_str(edit.by);
            at = edit.to;
        }
        (self.out, self.runs) = (out, runs);
    }

    /// Masks each character that `older`, a result of the same text, does not show; blanks
    /// and masks alone stay. Answers how many places it masked.
    ///
    /// Test: `a_covered_result_shows_only_what_both_results_show`.
    pub(crate) fn cover(&mut self, older: &Self) -> u64 {
        let (mut edits, mut next) = (Vec::new(), 0);
        for run in &self.runs {
            let (mut at, end) = (run.sent, run.sent + run.len);
            let mut hide = |from: usize, to: usize| {
                let (from, to) = (run.at + from - run.sent, run.at + to - run.sent);
                if self.out[from..to].replace(MASK, "").trim().is_empty() {
                    return;
                }
                let beside = self.out[..from].ends_with(MASK) || self.out[to..].starts_with(MASK);
                let by = if beside { "" } else { MASK };
                edits.push(Edit { from, to, by });
            };
            while let Some(shown) = older.runs.get(next).filter(|r| r.sent < end) {
                if shown.sent > at {
                    hide(at, shown.sent);
                }
                at = at.max(shown.sent + shown.len);
                if at >= end {
                    break;
                }
                next += 1;
            }
            if at < end {
                hide(at, end);
            }
        }
        self.edit(&edits);
        edits.len() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `text` with the parts of `hidden` masked, one after another.
    fn shown(text: &str, hidden: &[&str]) -> Shown {
        let mut state = Shown::new(text);
        for part in hidden {
            let from = state.out.find(part).expect("part");
            state.edit(&[mask(from, from + part.len())]);
        }
        state
    }

    #[test]
    fn a_covered_result_shows_only_what_both_results_show() {
        let text = "aa bb cc dd ee";
        for (new, old, want, places) in [
            (vec!["bb"], vec!["bb"], "aa [REDACTED] cc dd ee", 0),
            (vec!["bb"], vec!["dd"], "aa [REDACTED] cc [REDACTED] ee", 1),
            (vec!["bb cc"], vec!["cc dd"], "aa [REDACTED] ee", 1),
            (
                vec![],
                vec!["aa", "cc dd ee"],
                "[REDACTED] bb [REDACTED]",
                2,
            ),
            (
                vec!["aa", "ee"],
                vec!["bb cc dd"],
                "[REDACTED] [REDACTED] [REDACTED]",
                1,
            ),
            (
                vec!["bb"],
                vec!["bb ", "aa"],
                "[REDACTED] [REDACTED] cc dd ee",
                1,
            ),
        ] {
            let mut state = shown(text, &new);
            assert_eq!(state.cover(&shown(text, &old)), places, "{want}");
            assert_eq!(state.out, want);
        }
    }

    #[test]
    fn an_edit_of_an_edited_text_keeps_the_places_of_the_first() {
        let mut state = shown("one two three", &["one"]);
        assert_eq!(state.out, "[REDACTED] two three");
        let drop = Edit {
            from: 5,
            to: 14,
            by: "",
        };
        state.edit(&[drop]);
        assert_eq!(state.out, "[REDA three");
        let mut whole = Shown::new("one two three");
        assert_eq!(whole.cover(&state), 1);
        assert_eq!(whole.out, "[REDACTED] three");
    }
}
