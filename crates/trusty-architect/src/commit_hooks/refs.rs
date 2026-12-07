//! The task-id text rules of `commit_hooks.py`, written by hand (no regex
//! engine in this crate, see Cargo.toml #9171 A1).
//!
//! Why: the hook finds, checks and stamps a task id in a commit message with
//! Python `re` patterns on `str`; `\w` and `\d` are Unicode there.
//! What: [`task_ref`] (`TASK_RE`), [`stamp`] (the bare-id `re.sub`),
//! [`mmdd`] (`_mmdd`), [`exempt_subject`] (`EXEMPT_RE`) and
//! [`has_tokens_line`] (`^Tokens:` under `re.M`).
//! Test: `task_ref_matches_python_re`, `stamp_matches_python_re_sub`.
// #12282: the W2b commit hooks port.

use crate::pystr::{digit_value, is_word, lstrip, splitlines, strip};

fn lower_alnum(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

/// The end of `TASK_RE`'s id part (`[a-z][a-z0-9]{1,5}-T[0-9a-z]{2,3}`)
/// starting at `i`, for each length the regex would try, longest first.
fn id_ends(t: &[char], i: usize) -> Vec<usize> {
    if !t.get(i).is_some_and(char::is_ascii_lowercase) {
        return Vec::new();
    }
    let run = t[i + 1..].iter().take_while(|c| lower_alnum(**c)).count();
    // `-` is outside the class, so the prefix must end exactly at the run's end.
    if !(1..=5).contains(&run)
        || t.get(i + 1 + run) != Some(&'-')
        || t.get(i + 2 + run) != Some(&'T')
    {
        return Vec::new();
    }
    let tail = i + 3 + run;
    let n = t[tail..]
        .iter()
        .take(3)
        .take_while(|c| lower_alnum(**c))
        .count();
    (2..=n).rev().map(|k| tail + k).collect()
}

/// `(?![\w@])` at `end`.
fn free_after(t: &[char], end: usize) -> bool {
    t.get(end).is_none_or(|c| !(is_word(*c) || *c == '@'))
}

/// `TASK_RE.search(body)` with groups 1 and 2.
fn search(t: &[char]) -> Option<(String, Option<String>)> {
    for i in 0..t.len() {
        if i > 0 && is_word(t[i - 1]) {
            continue; // `\b` before a word character
        }
        for end in id_ends(t, i) {
            let id: String = t[i..end].iter().collect();
            let dated = t.get(end) == Some(&'@')
                && t.len() >= end + 5
                && t[end + 1..end + 5]
                    .iter()
                    .all(|c| digit_value(*c).is_some());
            if dated && free_after(t, end + 5) {
                return Some((id, Some(t[end + 1..end + 5].iter().collect())));
            }
            if free_after(t, end) {
                return Some((id, None));
            }
        }
    }
    None
}

/// `task_ref(msg)`: the first `(id, MMDD or None)` outside `#` comment lines.
pub fn task_ref(msg: &str) -> Option<(String, Option<String>)> {
    let body = splitlines(msg)
        .into_iter()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n");
    search(&body.chars().collect::<Vec<_>>())
}

/// `re.sub(r"(?<![\w@-])" + re.escape(tid) + r"(?![\w@])", f"{tid}@{date}", msg)`.
pub(crate) fn stamp(msg: &str, tid: &str, date: &str) -> String {
    let t: Vec<char> = msg.chars().collect();
    let id: Vec<char> = tid.chars().collect();
    let mut out = String::with_capacity(msg.len() + 8);
    let mut i = 0;
    while i < t.len() {
        let before_ok = i == 0 || !(is_word(t[i - 1]) || t[i - 1] == '@' || t[i - 1] == '-');
        if before_ok && t[i..].starts_with(&id) && free_after(&t, i + id.len()) {
            out.push_str(tid);
            out.push('@');
            out.push_str(date);
            i += id.len();
        } else {
            out.push(t[i]);
            i += 1;
        }
    }
    out
}

/// `_mmdd(created)`: `'2026-11-16T19:25Z'` to `'1116'` (`\d{4}-(\d\d)-(\d\d)` at the start).
pub(crate) fn mmdd(created: &str) -> Option<String> {
    let t: Vec<char> = created.chars().collect();
    let d = |k: usize| t.get(k).is_some_and(|c| digit_value(*c).is_some());
    let ok = (0..4).all(d)
        && t.get(4) == Some(&'-')
        && d(5)
        && d(6)
        && t.get(7) == Some(&'-')
        && d(8)
        && d(9);
    ok.then(|| [t[5], t[6], t[8], t[9]].iter().collect())
}

/// `EXEMPT_RE.match(first line)`: a merge or revert subject.
pub(crate) fn exempt_subject(msg: &str) -> bool {
    let first = if strip(msg).is_empty() {
        ""
    } else {
        splitlines(lstrip(msg)).first().copied().unwrap_or("")
    };
    first.starts_with("Merge ") || first.starts_with("Revert ")
}

/// `re.search(r"^Tokens:", msg, re.M)`.
pub(crate) fn has_tokens_line(msg: &str) -> bool {
    msg.split('\n').any(|l| l.starts_with("Tokens:"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ref_matches_python_re() {
        // Expected values printed by Python 3.14 `commit_hooks.task_ref`.
        let r = |s: &str| task_ref(s).map(|(a, b)| format!("{a}|{}", b.unwrap_or_default()));
        assert_eq!(r("fix (zz-T5n)").as_deref(), Some("zz-T5n|"));
        assert_eq!(r("zz-T5nx done").as_deref(), Some("zz-T5nx|"));
        assert_eq!(r("x ab-T12@1116.").as_deref(), Some("ab-T12|1116"));
        assert_eq!(r("ab-T12@11161").as_deref(), None);
        assert_eq!(r("ab-T123@1116").as_deref(), Some("ab-T123|1116"));
        assert_eq!(r("xab-T12 ab-T12_").as_deref(), Some("xab-T12|"));
        assert_eq!(r("ab-T12_ -T1").as_deref(), None);
        assert_eq!(r("# zz-T5n\nreal zz-Tcd").as_deref(), Some("zz-Tcd|"));
        assert_eq!(r("abcdefg-T12 bcdefg-T12").as_deref(), Some("bcdefg-T12|"));
        assert_eq!(
            r("ab-T12@\u{663}\u{663}\u{663}\u{663}").as_deref(),
            Some("ab-T12|\u{663}\u{663}\u{663}\u{663}")
        );
    }

    #[test]
    fn stamp_matches_python_re_sub() {
        assert_eq!(
            stamp(
                "a zz-Tab, xzz-Tab -zz-Tab zz-Tab@1 zz-Tabc zz-Tab",
                "zz-Tab",
                "1116"
            ),
            "a zz-Tab@1116, xzz-Tab -zz-Tab zz-Tab@1 zz-Tabc zz-Tab@1116"
        );
        assert_eq!(mmdd("2026-11-16T19:25Z").as_deref(), Some("1116"));
        assert_eq!(mmdd("x2026-11-16"), None);
        assert!(
            exempt_subject("\n  Merge branch 'x'\n")
                && !exempt_subject("Merged x")
                && !exempt_subject(" \n")
        );
        assert!(has_tokens_line("a\nTokens: x") && !has_tokens_line("a Tokens: x"));
    }
}
