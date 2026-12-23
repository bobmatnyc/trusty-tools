//! Free text fitted to its cap instead of refused (#12294, freeze 2b2096bf06).
//!
//! Why: `datg.py` (IN0077) cuts an over-long free-text value to one line at a
//! word, ending with an ellipsis, and says so on stderr, where it used to
//! refuse the whole write. `ilio.py`'s dry run turns the fit off, so an IL
//! block field over its cap is still a reject there.
//! What: [`FIT`] and [`set_fit`] (`datg.FIT`), [`take_fitted`] (the
//! `<name> fitted to N chars (limit M)` lines, printed by the CLI),
//! [`fit`] (`_fit`), [`lim_fit`] (`_lim(..., fit=True)`), [`title_fit`]
//! (`_title`) and [`fit_text`] (`msg_limits.fit_text`, used by `act`).
//! Test: `fit_cuts_at_a_word_with_an_ellipsis`, `fit_off_refuses_as_before`,
//! `fit_text_cuts_at_a_sentence_then_a_word`.

use super::error::IlResult;
use super::json::Json;
use super::limits::{TITLE_MAX, lim, py_or, title};
use crate::pyjson_load::PyValue;
use crate::pystr::{collapse_space, strip};
use std::cell::{Cell, RefCell};

thread_local! {
    /// `datg.FIT`: on for the datg CLI, off for an ilio run.
    static FIT: Cell<bool> = const { Cell::new(true) };
    /// The stderr lines `_fit` printed, in order.
    static FITTED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Sets `datg.FIT` for this thread; returns the previous value.
pub fn set_fit(on: bool) -> bool {
    FIT.with(|f| f.replace(on))
}

/// Takes the `fitted to` lines noted since the last call.
pub fn take_fitted() -> Vec<String> {
    FITTED.with(|v| std::mem::take(&mut *v.borrow_mut()))
}

/// `msg_limits.short`: folded, cut at the last word that fits, ended with `…`.
pub fn short_word(v: &str, mx: usize) -> String {
    crate::hooks::pending_dedupe::short(&PyValue::Str(v.to_owned()), mx)
}

/// Why: an over-long note failed a whole write (IN0077).
/// What: `_fit`: when fitting is on and `v` is over `mx` characters (or holds
/// a newline where one line is wanted), [`short_word`] at `mx` and one
/// `<name> fitted to N chars (limit M)` line; otherwise `v` unchanged.
/// Test: `fit_cuts_at_a_word_with_an_ellipsis`.
pub fn fit(v: &str, name: &str, mx: usize, ml: bool) -> String {
    let over = v.chars().count() > mx || (!ml && v.contains('\n'));
    if !(FIT.with(Cell::get) && over) {
        return v.to_owned();
    }
    let out = short_word(v, mx);
    let line = format!(
        "{name} fitted to {} chars (limit {mx})",
        out.chars().count()
    );
    note_fitted(line);
    out
}

/// Notes one stderr line of a fit (the `print(..., file=sys.stderr)` of `_fit` and `apply_act`).
pub fn note_fitted(line: String) {
    FITTED.with(|l| l.borrow_mut().push(line));
}

/// `_lim(v, name, mx, req, ml, fit=True)`: a non-empty value is fitted, then checked as [`lim`] does.
///
/// # Errors
/// `Invalid` with `datg.py`'s message (an empty required value, or fitting off).
pub fn lim_fit(v: Option<&Json>, name: &str, mx: usize, req: bool, ml: bool) -> IlResult<String> {
    let s = match v {
        None | Some(Json::Null) => String::new(),
        Some(j) => strip(&j.py_str()).to_owned(),
    };
    if s.is_empty() {
        return lim(v, name, mx, req, ml);
    }
    lim(Some(&Json::from(fit(&s, name, mx, ml))), name, mx, req, ml)
}

/// `_title`: a title over [`TITLE_MAX`] or holding a newline is fitted first (2b2096bf06).
///
/// # Errors
/// `Invalid` when empty, or too long with fitting off.
pub fn title_fit(v: Option<&Json>) -> IlResult<String> {
    let t = strip(&py_or(v)).to_owned();
    if !t.is_empty() && (t.chars().count() > TITLE_MAX || t.contains('\n')) {
        return title(Some(&Json::from(fit(&t, "title", TITLE_MAX, false))));
    }
    title(v)
}

/// Why: `act` fields keep whole sentences where they can (IN0077).
/// What: `msg_limits.fit_text`: `(stored, cut)`; whitespace folded; when over
/// `limit`, cut at the last `.`/`!`/`?` followed by a space that fits, else
/// at the last word, else hard at `limit`.
/// Test: `fit_text_cuts_at_a_sentence_then_a_word`.
pub fn fit_text(text: &str, limit: usize) -> (String, bool) {
    let t: Vec<char> = collapse_space(text).chars().collect();
    if t.len() <= limit {
        return (t.into_iter().collect(), false);
    }
    // `[.!?](?=\s|$)` over `t[:limit + 1]`, keeping ends <= limit; `t` is folded, so `\s` is a space.
    let end = (0..limit)
        .rev()
        .find(|&i| matches!(t[i], '.' | '!' | '?') && t[i + 1] == ' ');
    if let Some(i) = end {
        return (t[..=i].iter().collect(), true);
    }
    if t[limit] == ' ' {
        return (t[..limit].iter().collect(), true);
    }
    let head = &t[..limit];
    let out: String = match head.iter().rposition(|c| *c == ' ') {
        Some(sp) if sp > 0 => head[..sp]
            .iter()
            .collect::<String>()
            .trim_end_matches(crate::pystr::is_space)
            .to_owned(),
        _ => head.iter().collect(),
    };
    (out, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_cuts_at_a_word_with_an_ellipsis() {
        let _ = take_fitted();
        let v = lim_fit(
            Some(&Json::from("alpha beta gamma")),
            "finish",
            12,
            false,
            false,
        );
        assert_eq!(v.expect("fitted"), "alpha beta…");
        assert_eq!(
            take_fitted(),
            vec!["finish fitted to 11 chars (limit 12)".to_owned()]
        );
        assert_eq!(fit("short", "x", 9, false), "short");
        assert!(take_fitted().is_empty());
        // A newline alone folds the title to one line, with no ellipsis: nothing was cut.
        assert_eq!(
            title_fit(Some(&Json::from("a\nb"))).expect("one line"),
            "a b"
        );
        assert_eq!(
            take_fitted(),
            vec!["title fitted to 3 chars (limit 120)".to_owned()]
        );
    }

    #[test]
    fn fit_off_refuses_as_before() {
        let was = set_fit(false);
        let e = lim_fit(Some(&Json::from("abcdef")), "answer", 5, false, true);
        assert_eq!(
            e.expect_err("refused").to_string(),
            "answer must be <= 5 chars (got 6)"
        );
        assert!(title_fit(Some(&Json::from("x".repeat(121)))).is_err());
        set_fit(was);
        assert!(take_fitted().is_empty());
    }

    #[test]
    fn fit_text_cuts_at_a_sentence_then_a_word() {
        assert_eq!(fit_text("One. Two three", 10), ("One.".to_owned(), true));
        assert_eq!(fit_text("abc defgh ij", 9), ("abc defgh".to_owned(), true));
        assert_eq!(fit_text("abc defghij", 8), ("abc".to_owned(), true));
        assert_eq!(fit_text("abcdefghij", 4), ("abcd".to_owned(), true));
        assert_eq!(fit_text("a\n b", 9), ("a b".to_owned(), false));
    }
}
