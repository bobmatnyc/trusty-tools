//! The task-id grammar the tracking scripts share: `task_tag.IL_ID`,
//! `task_tag.DASH_ID` and the loose `Task: <id>` token (`find_tasks`), plus
//! `task_progress.TASK_RE` / `PCT_RE`.
//!
//! Why: the crate has no regex engine (#9171 A1), so each pattern is a hand
//! matcher that reproduces the regex's backtracking for the inputs it can see.
//! What: [`is_il_id`], [`is_dash_id`], [`find_tasks`], [`progress_ids`],
//! [`pct_in_line`], and [`task_ref`], the ledger-only task check `trusty-mpm`
//! runs on relays and PM dispatches (#12897).
//! Test: `tests/tasks_track_parity.rs` (`find_tasks_matches_python`,
//! `line_events_match_python`).
// #12292: W3d1 tasks part 1.

use crate::pystr::{digit_value, is_digit, is_space, is_word};

/// `[0-9a-km-np-z]`: a base-34 id digit (no `l`, no `o`).
pub(super) fn b34(c: char) -> bool {
    c.is_ascii_digit() || (c.is_ascii_lowercase() && c != 'l' && c != 'o')
}

/// `[a-z][a-z0-9]{1,7}-T[0-9a-km-np-z]{2}` at `t[i..]`: its length.
pub(super) fn il_len(t: &[char], i: usize) -> Option<usize> {
    if !t.get(i).is_some_and(char::is_ascii_lowercase) {
        return None;
    }
    let run = t[i + 1..]
        .iter()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .count();
    let dash = i + 1 + run;
    let ok = (1..=7).contains(&run)
        && t.get(dash) == Some(&'-')
        && t.get(dash + 1) == Some(&'T')
        && t.get(dash + 2).is_some_and(|c| b34(*c))
        && t.get(dash + 3).is_some_and(|c| b34(*c));
    ok.then_some(run + 5)
}

/// Strip the one trailing newline `$` tolerates in `re.match("^...$")`.
fn chars_for_full(s: &str) -> Vec<char> {
    s.strip_suffix('\n').unwrap_or(s).chars().collect()
}

/// `re.match(r"^" + IL_ID + r"$", s)`.
pub fn is_il_id(s: &str) -> bool {
    let t = chars_for_full(s);
    il_len(&t, 0) == Some(t.len())
}

/// `re.match(r"^" + DASH_ID + r"$", s)`: `T` and two to four base-34 digits.
pub fn is_dash_id(s: &str) -> bool {
    let t = chars_for_full(s);
    t.first() == Some(&'T') && (3..=5).contains(&t.len()) && t[1..].iter().all(|c| b34(*c))
}

/// `(?![\w@-])` at `t[e]`.
fn loose_end(t: &[char], e: usize) -> bool {
    t.get(e)
        .is_none_or(|c| !(is_word(*c) || *c == '@' || *c == '-'))
}

/// `\d{4}` at `t[i..]`.
pub(super) fn four_digits(t: &[char], i: usize) -> bool {
    (i..i + 4).all(|k| t.get(k).is_some_and(|c| is_digit(*c)))
}

/// One `LOOSE_RE` match whose `Task:` starts at `i`: `(id, end)`.
fn loose_at(t: &[char], i: usize) -> Option<(String, usize)> {
    const HEAD: [char; 5] = ['T', 'a', 's', 'k', ':'];
    if !t[i..].starts_with(&HEAD) {
        return None;
    }
    if i > 0 && (is_word(t[i - 1]) || t[i - 1] == '-') {
        return None;
    }
    let j = i
        + 5
        + t[i + 5..]
            .iter()
            .take_while(|c| **c == ' ' || **c == '\t')
            .count();
    if let Some(n) = il_len(t, j) {
        let id: String = t[j..j + n].iter().collect();
        if t.get(j + n) == Some(&'@') && four_digits(t, j + n + 1) && loose_end(t, j + n + 5) {
            return Some((id, j + n + 5));
        }
        if loose_end(t, j + n) {
            return Some((id, j + n));
        }
    }
    if t.get(j) != Some(&'T') {
        return None;
    }
    let run = t[j + 1..].iter().take_while(|c| b34(**c)).count();
    (2..=run.min(4))
        .rev()
        .find(|n| loose_end(t, j + 1 + n))
        .map(|n| (t[j..j + 1 + n].iter().collect(), j + 1 + n))
}

/// `[s["id"] for s in task_tag.find_tasks(text)]`, in text order.
pub fn find_tasks(text: &str) -> Vec<String> {
    let t: Vec<char> = text.chars().collect();
    let (mut i, mut out) = (0, Vec::new());
    while i < t.len() {
        match loose_at(&t, i) {
            Some((id, end)) => {
                out.push(id);
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

/// Where a `Task: <id>` reference may sit (#12897).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAnchor {
    /// A line whose first non-blank text is `Task:`: a dispatch prompt.
    Line,
    /// `Task:` anywhere after a non-word, non-`-` character: a one-line relay.
    Token,
}

/// One Intent Ledger task reference: `<code>-T<xx>`, with its `MMDD` stamp
/// when the text carried one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRef {
    /// The ledger id, `zz-T0x`.
    pub id: String,
    /// The `MMDD` after `@`, or `None` for an unstamped reference.
    pub stamp: Option<String>,
}

/// One `Task: <IL id>[@MMDD]` whose `Task:` starts at `t[i]`.
fn il_ref_at(t: &[char], i: usize) -> Option<TaskRef> {
    const HEAD: [char; 5] = ['T', 'a', 's', 'k', ':'];
    if !t.get(i..).is_some_and(|rest| rest.starts_with(&HEAD)) {
        return None;
    }
    let j = i
        + 5
        + t[i + 5..]
            .iter()
            .take_while(|c| **c == ' ' || **c == '\t')
            .count();
    let n = il_len(t, j)?;
    let id: String = t[j..j + n].iter().collect();
    if t.get(j + n) == Some(&'@') && four_digits(t, j + n + 1) && loose_end(t, j + n + 5) {
        let stamp = t[j + n + 1..j + n + 5].iter().collect();
        return Some(TaskRef {
            id,
            stamp: Some(stamp),
        });
    }
    loose_end(t, j + n).then_some(TaskRef { id, stamp: None })
}

/// The first Intent Ledger task reference in `text`, read at `anchor`.
///
/// Why: a relay and a PM dispatch must name the task they serve (#12897), and
/// `trusty-mpm` checks both with this one matcher, so the id grammar has one
/// Rust spelling for the check. Only ledger ids pass: a dashboard id (`T93`),
/// a goal id (`ti-G01`) or an issue number (`#12897`) is not a task reference.
/// What: `Task:`, optional blanks, `[a-z][a-z0-9]{1,7}-T[0-9a-km-np-z]{2}`,
/// an optional `@\d{4}`, then `(?![\w@-])`. [`TaskAnchor::Line`] reads it at
/// the start of a line (leading blanks allowed); [`TaskAnchor::Token`] reads
/// it anywhere `find_tasks` would. Grammar only: no ledger lookup.
/// Test: `task_ref_accepts_stamped_and_unstamped_ledger_ids`,
/// `task_ref_rejects_goal_dashboard_and_issue_ids`,
/// `task_ref_line_anchor_needs_a_line_start`.
pub fn task_ref(text: &str, anchor: TaskAnchor) -> Option<TaskRef> {
    match anchor {
        TaskAnchor::Line => text.lines().find_map(|line| {
            let t: Vec<char> = line.trim_start().chars().collect();
            il_ref_at(&t, 0)
        }),
        TaskAnchor::Token => {
            let t: Vec<char> = text.chars().collect();
            (0..t.len())
                .filter(|&i| i == 0 || !(is_word(t[i - 1]) || t[i - 1] == '-'))
                .find_map(|i| il_ref_at(&t, i))
        }
    }
}

/// `(?![\w@])` at `t[e]`.
fn progress_end(t: &[char], e: usize) -> bool {
    t.get(e).is_none_or(|c| !(is_word(*c) || *c == '@'))
}

/// One `task_progress.TASK_RE` match at `i`: `(group 1, end)`.
fn progress_at(t: &[char], i: usize) -> Option<(String, usize)> {
    if !t[i].is_ascii_lowercase() || (i > 0 && is_word(t[i - 1])) {
        return None;
    }
    let run = t[i + 1..]
        .iter()
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .count();
    let dash = i + 1 + run;
    if !(1..=5).contains(&run) || t.get(dash) != Some(&'-') || t.get(dash + 1) != Some(&'T') {
        return None;
    }
    let tail = t[dash + 2..]
        .iter()
        .take(3)
        .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .count();
    for n in (2..=tail).rev() {
        let e = dash + 2 + n;
        let id: String = t[i..e].iter().collect();
        if t.get(e) == Some(&'@') && four_digits(t, e + 1) && progress_end(t, e + 5) {
            return Some((id, e + 5));
        }
        if progress_end(t, e) {
            return Some((id, e));
        }
    }
    None
}

/// `dict.fromkeys(m.group(1) for m in TASK_RE.finditer(text))`.
pub fn progress_ids(text: &str) -> Vec<String> {
    let t: Vec<char> = text.chars().collect();
    let (mut i, mut out) = (0, Vec::<String>::new());
    while i < t.len() {
        match progress_at(&t, i) {
            Some((id, end)) => {
                if !out.contains(&id) {
                    out.push(id);
                }
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

/// `int(PCT_RE.search(line).group(1))` (`\bpct:\s*(\d{1,3})\b`), or `None`.
pub fn pct_in_line(line: &str) -> Option<i64> {
    const HEAD: [char; 4] = ['p', 'c', 't', ':'];
    let t: Vec<char> = line.chars().collect();
    (0..t.len()).find_map(|i| {
        if !t[i..].starts_with(&HEAD) || (i > 0 && is_word(t[i - 1])) {
            return None;
        }
        let j = i + 4 + t[i + 4..].iter().take_while(|c| is_space(**c)).count();
        let d = t[j..].iter().take_while(|c| is_digit(**c)).count();
        ((1..=3).contains(&d) && t.get(j + d).is_none_or(|c| !is_word(*c))).then(|| {
            t[j..j + d]
                .iter()
                .filter_map(|c| digit_value(*c))
                .fold(0, |a, v| a * 10 + i64::from(v))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::{TaskAnchor, TaskRef, task_ref};

    fn r(id: &str, stamp: Option<&str>) -> Option<TaskRef> {
        Some(TaskRef {
            id: id.to_owned(),
            stamp: stamp.map(str::to_owned),
        })
    }

    // #12897: the two ledger forms the ruling names pass at both anchors.
    #[test]
    fn task_ref_accepts_stamped_and_unstamped_ledger_ids() {
        for anchor in [TaskAnchor::Line, TaskAnchor::Token] {
            assert_eq!(
                task_ref("Task: zz-T0x@0101", anchor),
                r("zz-T0x", Some("0101"))
            );
            assert_eq!(task_ref("Task: zz-T0x", anchor), r("zz-T0x", None));
            assert_eq!(
                task_ref("Task: zz-T00@0101 | done: x", anchor),
                r("zz-T00", Some("0101"))
            );
        }
        assert_eq!(
            task_ref("please rebase. Task: zz-T00.", TaskAnchor::Token),
            r("zz-T00", None)
        );
    }

    // #12897: goal, dashboard and issue ids, and run-on tokens, are not tasks.
    #[test]
    fn task_ref_rejects_goal_dashboard_and_issue_ids() {
        for text in [
            "Task: ti-G01",
            "Task: #12897",
            "Task: T93",
            "Task: zz-T00@01012",
            "Task: zz-T00x",
            "xTask: zz-T00",
            "no task here",
            "",
        ] {
            assert_eq!(task_ref(text, TaskAnchor::Token), None, "{text}");
            assert_eq!(task_ref(text, TaskAnchor::Line), None, "{text}");
        }
    }

    // #12897: the line anchor reads only a line that starts with `Task:`.
    #[test]
    fn task_ref_line_anchor_needs_a_line_start() {
        let mid = "Fix it. Task: zz-T00@0101";
        assert_eq!(task_ref(mid, TaskAnchor::Line), None);
        assert_eq!(task_ref(mid, TaskAnchor::Token), r("zz-T00", Some("0101")));
        let prompt = "Goal: zz-G00\n  Task: zz-T00\nBody";
        assert_eq!(task_ref(prompt, TaskAnchor::Line), r("zz-T00", None));
        let bad_first = "Task: [Specific action]\nTask: zz-T01@0101";
        assert_eq!(
            task_ref(bad_first, TaskAnchor::Line),
            r("zz-T01", Some("0101"))
        );
    }
}
