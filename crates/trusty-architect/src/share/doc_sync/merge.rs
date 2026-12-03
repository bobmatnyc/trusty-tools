//! `doc_sync.three_way` and `apply_hunks`: Doc-side hunks classified against the master.
//!
//! Why: a pull must bring Doc edits back without overwriting master edits
//! made since the publish; each hunk is `clean` (master unchanged there),
//! `conflict`, or `already` (the master has the Doc text).
//! What: [`three_way`] diffs base against theirs (the current Doc export)
//! and maps each hunk's base lines onto the master through the base/master
//! matching blocks. [`apply_hunks`] rewrites only clean hunks, keeping the
//! master's heading/list prefix, and turns a table row a text export cannot
//! map into a conflict. Both mirror the script step for step, including
//! `difflib`'s matcher ([`crate::share::difflib`]).
//! Test: `share_doc_sync_matches_python_goldens` (the `pull-*` cases).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::{DocSyncError, raised};
use crate::pystr::{is_digit, is_space, strip};
use crate::share::difflib::Matcher;
use crate::share::normalise::{Block, blocks};

/// A hunk's classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The master is unchanged where the Doc changed.
    Clean,
    /// The master also changed there, or the hunk cannot be mapped.
    Conflict,
    /// The master already has the Doc text.
    Already,
}

impl Status {
    /// The script's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Conflict => "conflict",
            Self::Already => "already",
        }
    }
}

/// One Doc-side change (`h` in the script).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    /// `replace`, `delete` or `insert`.
    pub kind: &'static str,
    /// The base comparison forms the Doc replaced.
    pub base: Vec<String>,
    /// The Doc's lines for the range.
    pub theirs: Vec<Block>,
    /// The master lines the range maps to.
    pub ours: Vec<Block>,
    /// For an insertion: the master line it follows (0 = top).
    pub anchor: Option<usize>,
    /// The classification.
    pub status: Status,
    /// Why it is not clean (empty when clean).
    pub reason: &'static str,
    /// The master line the report names.
    pub loc: Option<usize>,
}

/// `_find_run(seq, run)`: the first index where `run` occurs in `seq`.
fn find_run(seq: &[String], run: &[String]) -> Option<usize> {
    if run.is_empty() || run.len() > seq.len() {
        return None;
    }
    (0..=seq.len() - run.len()).find(|&k| seq[k..k + run.len()] == *run)
}

fn norms(b: &[Block]) -> Vec<String> {
    b.iter().map(|x| x.norm.clone()).collect()
}

/// `three_way(base, theirs, ours)`.
pub fn three_way(base: &str, theirs: &str, ours: &str) -> Vec<Hunk> {
    let (bb, tb, ob) = (blocks(base), blocks(theirs), blocks(ours));
    let (bn, tn, on) = (norms(&bb), norms(&tb), norms(&ob));
    let mut mapped: HashMap<usize, usize> = HashMap::new();
    for (a, b, size) in Matcher::new(&bn, &on, false).matching_blocks() {
        for k in 0..size {
            mapped.insert(a + k, b + k);
        }
    }
    let mut hunks = Vec::new();
    for op in Matcher::new(&bn, &tn, false).opcodes() {
        if op.tag == "equal" {
            continue;
        }
        let mut h = Hunk {
            kind: op.tag,
            base: bn[op.i1..op.i2].to_vec(),
            theirs: tb[op.j1..op.j2].to_vec(),
            ours: Vec::new(),
            anchor: None,
            status: Status::Clean,
            reason: "",
            loc: None,
        };
        let theirs_norms = norms(&h.theirs);
        if op.i1 < op.i2 {
            let js: Vec<Option<usize>> = (op.i1..op.i2).map(|i| mapped.get(&i).copied()).collect();
            let run: Option<Vec<usize>> = js.iter().copied().collect();
            let consecutive = run
                .as_ref()
                .filter(|r| r.iter().enumerate().all(|(n, j)| *j == r[0] + n));
            if let Some(r) = consecutive {
                h.ours = ob[r[0]..=r[r.len() - 1]].to_vec();
            } else {
                h.status = Status::Conflict;
                h.reason = "master also changed these paragraphs";
                if let Some(seg) = find_run(&on, &theirs_norms).filter(|_| !h.theirs.is_empty()) {
                    h.status = Status::Already;
                    h.reason = "master already has the Doc text";
                    h.ours = vec![ob[seg].clone()];
                }
            }
        } else {
            if op.i1 == 0 {
                h.anchor = Some(0);
            } else if let Some(&m) = mapped.get(&(op.i1 - 1)) {
                h.anchor = Some(ob[m].lineno);
            } else {
                h.status = Status::Conflict;
                h.reason = "master changed the paragraph this insertion follows";
            }
            if h.status == Status::Clean && find_run(&on, &theirs_norms).is_some() {
                h.status = Status::Already;
                h.reason = "master already has the Doc text";
            }
        }
        h.loc = h.ours.first().map(|o| o.lineno).or(h.anchor);
        hunks.push(h);
    }
    hunks
}

/// `prefix_of(line)`: `^(\s*(?:#+\s+|[-*+]\s+|\d+[.)]\s+|>\s*))`.
pub(crate) fn prefix_of(line: &str) -> &str {
    let c: Vec<(usize, char)> = line.char_indices().collect();
    let at = |i: usize| c.get(i).map(|x| x.1);
    let spaces = |mut i: usize| {
        while at(i).is_some_and(is_space) {
            i += 1;
        }
        i
    };
    let i = spaces(0);
    let end = match at(i) {
        Some('#') => {
            let mut j = i;
            while at(j) == Some('#') {
                j += 1;
            }
            Some(spaces(j)).filter(|&e| e > j)
        }
        Some('-' | '*' | '+') => Some(spaces(i + 1)).filter(|&e| e > i + 1),
        Some(d) if is_digit(d) => {
            let mut j = i;
            while at(j).is_some_and(is_digit) {
                j += 1;
            }
            if matches!(at(j), Some('.' | ')')) {
                Some(spaces(j + 1)).filter(|&e| e > j + 1)
            } else {
                None
            }
        }
        Some('>') => Some(spaces(i + 1)),
        _ => None,
    };
    match end {
        Some(e) => &line[..c.get(e).map_or(line.len(), |x| x.0)],
        None => "",
    }
}

/// `_is_table(line)`.
fn is_table(line: &str) -> bool {
    strip(line).starts_with('|')
}

/// `_new_text(theirs_raw, ours_raw)`: the Doc line with the master's prefix.
fn new_text(theirs_raw: &str, ours_raw: &str) -> Option<String> {
    if is_table(ours_raw) {
        return is_table(theirs_raw).then(|| strip(theirs_raw).to_owned());
    }
    let body = strip(theirs_raw);
    let body = &body[prefix_of(body).len()..];
    Some(format!("{}{body}", prefix_of(ours_raw)))
}

fn line(lines: &[&str], n: usize) -> Result<String, DocSyncError> {
    n.checked_sub(1)
        .and_then(|i| lines.get(i))
        .map(|l| (*l).to_owned())
        .ok_or_else(|| raised("IndexError", "list index out of range"))
}

/// `apply_hunks(master, hunks)`: the new master text and how many hunks went in.
///
/// Clean hunks only; one that cannot be mapped becomes a conflict in place.
///
/// # Errors
/// `IndexError` when a line number from `splitlines` has no `split("\n")` line.
pub fn apply_hunks(master: &str, hunks: &mut [Hunk]) -> Result<(String, usize), DocSyncError> {
    let lines: Vec<&str> = master.split('\n').collect();
    let mut drop: BTreeSet<usize> = BTreeSet::new();
    let mut repl: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut ins: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut applied = 0;
    for h in hunks.iter_mut().filter(|h| h.status == Status::Clean) {
        if h.kind == "insert" {
            let mut new: Vec<String> = h.theirs.iter().map(|t| strip(&t.raw).to_owned()).collect();
            let anchor = h.anchor.unwrap_or(0);
            if anchor > 0 {
                let raw = line(&lines, anchor)?;
                let plain = |l: &str| !(is_table(l) || !prefix_of(l).is_empty());
                if plain(&raw) && new.iter().all(|n| plain(n)) {
                    new.insert(0, String::new());
                }
            }
            ins.entry(anchor).or_default().extend(new);
            applied += 1;
            continue;
        }
        let olds: Vec<usize> = h.ours.iter().map(|o| o.lineno).collect();
        let mut new = Vec::new();
        let mut mapped = true;
        for (k, t) in h.theirs.iter().enumerate() {
            let o_raw = line(&lines, olds[k.min(olds.len() - 1)])?;
            match new_text(&t.raw, &o_raw) {
                Some(txt) => new.push(txt),
                None => {
                    mapped = false;
                    break;
                }
            }
        }
        if !mapped {
            h.status = Status::Conflict;
            h.reason = "table row cannot be mapped from a text export";
            continue;
        }
        drop.extend(olds.iter().skip(1));
        let mut spaced: Vec<String> = Vec::new();
        for txt in &new {
            // Plain paragraphs need a blank line between them.
            if !spaced.is_empty() && !(!prefix_of(txt).is_empty() || is_table(txt)) {
                spaced.push(String::new());
            }
            spaced.push(txt.clone());
        }
        repl.insert(olds[0], spaced);
        if new.is_empty() {
            drop.insert(olds[0]);
        }
        applied += 1;
    }
    let mut out: Vec<String> = ins.get(&0).cloned().unwrap_or_default();
    for (n, raw) in lines.iter().enumerate().map(|(i, l)| (i + 1, *l)) {
        if let Some(r) = repl.get(&n) {
            out.extend(r.iter().cloned());
        } else if !drop.contains(&n) {
            out.push(raw.to_owned());
        }
        if let Some(i) = ins.get(&n) {
            out.extend(i.iter().cloned());
        }
    }
    Ok((out.join("\n"), applied))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_of_matches_the_script_regex() {
        for (line, want) in [
            ("## Heading", "## "),
            ("  - item", "  - "),
            ("12) x", "12) "),
            ("> quote", "> "),
            (">quote", ">"),
            ("#nospace", ""),
            ("-", ""),
            ("1.x", ""),
            ("plain", ""),
            ("\u{3000}* ideo", "\u{3000}* "),
        ] {
            assert_eq!(prefix_of(line), want, "{line:?}");
        }
    }
}
