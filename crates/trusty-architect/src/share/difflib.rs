//! Python's `difflib.SequenceMatcher` and `unified_diff`, as `doc_sync.py` calls them.
//!
//! Why: the 3-way pull classifies Doc-side hunks from `SequenceMatcher`
//! opcodes, anchors comments by `ratio()`, and writes a `unified_diff`
//! patch; a different matcher would split hunks differently and the pull
//! file would differ from the script's.
//! What: [`Matcher`] is CPython's algorithm with no junk function:
//! `b2j` over `b`, the popular-element rule when `autojunk` is on and `b`
//! has 200 or more items, `find_longest_match` with its extension loops,
//! the queue in `get_matching_blocks`, `get_opcodes` and
//! `get_grouped_opcodes`. [`unified_diff`] is `difflib.unified_diff` with
//! no file dates and `lineterm="\n"`.
//! Test: `share_doc_sync_matches_python_goldens` (the pull and ratio cases),
//! `difflib_matches_python_on_small_sequences`.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

/// One opcode: `(tag, i1, i2, j1, j2)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Opcode {
    /// `"replace"`, `"delete"`, `"insert"` or `"equal"`.
    pub(crate) tag: &'static str,
    pub(crate) i1: usize,
    pub(crate) i2: usize,
    pub(crate) j1: usize,
    pub(crate) j2: usize,
}

/// `difflib.SequenceMatcher(None, a, b, autojunk)`.
pub(crate) struct Matcher<'a, T> {
    a: &'a [T],
    b: &'a [T],
    b2j: HashMap<&'a T, Vec<usize>>,
}

impl<'a, T: Eq + Hash> Matcher<'a, T> {
    /// The matcher with `b2j` built (`__chain_b`).
    pub(crate) fn new(a: &'a [T], b: &'a [T], autojunk: bool) -> Self {
        let mut b2j: HashMap<&'a T, Vec<usize>> = HashMap::new();
        for (i, elt) in b.iter().enumerate() {
            b2j.entry(elt).or_default().push(i);
        }
        let n = b.len();
        if autojunk && n >= 200 {
            let ntest = n / 100 + 1;
            let popular: HashSet<&T> = b2j
                .iter()
                .filter(|(_, idx)| idx.len() > ntest)
                .map(|(k, _)| *k)
                .collect();
            b2j.retain(|k, _| !popular.contains(k));
        }
        Self { a, b, b2j }
    }

    /// `find_longest_match(alo, ahi, blo, bhi)` as `(i, j, k)`.
    fn longest(&self, alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
        let (a, b) = (self.a, self.b);
        let (mut besti, mut bestj, mut bestsize) = (alo, blo, 0);
        let mut j2len: HashMap<usize, usize> = HashMap::new();
        for (i, item) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut next: HashMap<usize, usize> = HashMap::new();
            if let Some(js) = self.b2j.get(item) {
                for &j in js {
                    if j < blo {
                        continue;
                    }
                    if j >= bhi {
                        break;
                    }
                    let prev = j.checked_sub(1).and_then(|p| j2len.get(&p)).copied();
                    let k = prev.unwrap_or(0) + 1;
                    next.insert(j, k);
                    if k > bestsize {
                        (besti, bestj, bestsize) = (i + 1 - k, j + 1 - k, k);
                    }
                }
            }
            j2len = next;
        }
        // No junk function: `isbjunk` is always false, so only these two
        // loops extend (over elements the popular rule dropped from b2j).
        while besti > alo && bestj > blo && a[besti - 1] == b[bestj - 1] {
            (besti, bestj, bestsize) = (besti - 1, bestj - 1, bestsize + 1);
        }
        while besti + bestsize < ahi
            && bestj + bestsize < bhi
            && a[besti + bestsize] == b[bestj + bestsize]
        {
            bestsize += 1;
        }
        (besti, bestj, bestsize)
    }

    /// `get_matching_blocks()`, the `(len(a), len(b), 0)` sentinel last.
    pub(crate) fn matching_blocks(&self) -> Vec<(usize, usize, usize)> {
        let (la, lb) = (self.a.len(), self.b.len());
        let mut queue = vec![(0, la, 0, lb)];
        let mut found = Vec::new();
        while let Some((alo, ahi, blo, bhi)) = queue.pop() {
            let (i, j, k) = self.longest(alo, ahi, blo, bhi);
            if k > 0 {
                found.push((i, j, k));
                if alo < i && blo < j {
                    queue.push((alo, i, blo, j));
                }
                if i + k < ahi && j + k < bhi {
                    queue.push((i + k, ahi, j + k, bhi));
                }
            }
        }
        found.sort_unstable();
        let (mut i1, mut j1, mut k1) = (0, 0, 0);
        let mut out = Vec::new();
        for (i2, j2, k2) in found {
            if i1 + k1 == i2 && j1 + k1 == j2 {
                k1 += k2;
            } else {
                if k1 > 0 {
                    out.push((i1, j1, k1));
                }
                (i1, j1, k1) = (i2, j2, k2);
            }
        }
        if k1 > 0 {
            out.push((i1, j1, k1));
        }
        out.push((la, lb, 0));
        out
    }

    /// `get_opcodes()`.
    pub(crate) fn opcodes(&self) -> Vec<Opcode> {
        let (mut i, mut j) = (0, 0);
        let mut out = Vec::new();
        for (ai, bj, size) in self.matching_blocks() {
            let tag = if i < ai && j < bj {
                "replace"
            } else if i < ai {
                "delete"
            } else if j < bj {
                "insert"
            } else {
                ""
            };
            if !tag.is_empty() {
                out.push(Opcode {
                    tag,
                    i1: i,
                    i2: ai,
                    j1: j,
                    j2: bj,
                });
            }
            (i, j) = (ai + size, bj + size);
            if size > 0 {
                out.push(Opcode {
                    tag: "equal",
                    i1: ai,
                    i2: i,
                    j1: bj,
                    j2: j,
                });
            }
        }
        out
    }

    /// `ratio()`: `2 * matches / (len(a) + len(b))`, 1.0 for two empties.
    pub(crate) fn ratio(&self) -> f64 {
        let matches: usize = self.matching_blocks().iter().map(|m| m.2).sum();
        let total = self.a.len() + self.b.len();
        if total == 0 {
            1.0
        } else {
            2.0 * matches as f64 / total as f64
        }
    }

    /// `get_grouped_opcodes(n)`.
    fn grouped(&self, n: usize) -> Vec<Vec<Opcode>> {
        let mut codes = self.opcodes();
        if codes.is_empty() {
            codes.push(Opcode {
                tag: "equal",
                i1: 0,
                i2: 1,
                j1: 0,
                j2: 1,
            });
        }
        if let Some(c) = codes.first_mut().filter(|c| c.tag == "equal") {
            c.i1 = c.i1.max(c.i2.saturating_sub(n));
            c.j1 = c.j1.max(c.j2.saturating_sub(n));
        }
        if let Some(c) = codes.last_mut().filter(|c| c.tag == "equal") {
            c.i2 = c.i2.min(c.i1 + n);
            c.j2 = c.j2.min(c.j1 + n);
        }
        let nn = n + n;
        let mut groups = Vec::new();
        let mut group = Vec::new();
        for mut c in codes {
            if c.tag == "equal" && c.i2 - c.i1 > nn {
                group.push(Opcode {
                    i2: c.i2.min(c.i1 + n),
                    j2: c.j2.min(c.j1 + n),
                    ..c
                });
                groups.push(std::mem::take(&mut group));
                c.i1 = c.i1.max(c.i2.saturating_sub(n));
                c.j1 = c.j1.max(c.j2.saturating_sub(n));
            }
            group.push(c);
        }
        if !group.is_empty() && !(group.len() == 1 && group[0].tag == "equal") {
            groups.push(group);
        }
        groups
    }
}

/// `difflib._format_range_unified(start, stop)`.
fn range(start: usize, stop: usize) -> String {
    let length = stop - start;
    match length {
        1 => format!("{}", start + 1),
        0 => format!("{start},0"),
        _ => format!("{},{length}", start + 1),
    }
}

/// `"".join(difflib.unified_diff(a, b, fromfile, tofile))` over lines that keep their ends.
pub(crate) fn unified_diff(a: &[&str], b: &[&str], fromfile: &str, tofile: &str) -> String {
    let m = Matcher::new(a, b, true);
    let mut out = String::new();
    for (n, group) in m.grouped(3).iter().enumerate() {
        if n == 0 {
            out.push_str(&format!("--- {fromfile}\n+++ {tofile}\n"));
        }
        let (first, last) = (group[0], group[group.len() - 1]);
        out.push_str(&format!(
            "@@ -{} +{} @@\n",
            range(first.i1, last.i2),
            range(first.j1, last.j2)
        ));
        for c in group {
            let mut emit = |sign: char, lines: &[&str]| {
                for l in lines {
                    out.push(sign);
                    out.push_str(l);
                }
            };
            if c.tag == "equal" {
                emit(' ', &a[c.i1..c.i2]);
                continue;
            }
            if c.tag != "insert" {
                emit('-', &a[c.i1..c.i2]);
            }
            if c.tag != "delete" {
                emit('+', &b[c.j1..c.j2]);
            }
        }
    }
    out
}

/// Python `str.splitlines(True)`: each line keeps its line boundary.
pub(crate) fn splitlines_keepends(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut it = text.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !matches!(
            c,
            '\n' | '\r'
                | '\u{0b}'
                | '\u{0c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        ) {
            continue;
        }
        let mut end = i + c.len_utf8();
        if c == '\r' && it.peek().map(|&(_, n)| n) == Some('\n') {
            it.next();
            end += 1;
        }
        out.push(&text[start..end]);
        start = end;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    /// Values recorded from CPython 3.14 `difflib`.
    #[test]
    fn difflib_matches_python_on_small_sequences() {
        let (a, b) = (chars("abxcd"), chars("abcd"));
        let m = Matcher::new(&a, &b, true);
        assert_eq!(m.matching_blocks(), vec![(0, 0, 2), (3, 2, 2), (5, 4, 0)]);
        assert_eq!(m.ratio(), 2.0 * 4.0 / 9.0);
        let (a, b) = (chars("qabxcd"), chars("abycdf"));
        let tags: Vec<_> = Matcher::new(&a, &b, false)
            .opcodes()
            .iter()
            .map(|o| (o.tag, o.i1, o.i2, o.j1, o.j2))
            .collect();
        assert_eq!(
            tags,
            vec![
                ("delete", 0, 1, 0, 0),
                ("equal", 1, 3, 0, 2),
                ("replace", 3, 4, 2, 3),
                ("equal", 4, 6, 3, 5),
                ("insert", 6, 6, 5, 6),
            ]
        );
        let e: [&str; 0] = [];
        assert_eq!(Matcher::new(&e, &e, true).ratio(), 1.0);
        let diff = unified_diff(&["a\n", "b\n", "c"], &["a\n", "c"], "x", "y");
        assert_eq!(diff, "--- x\n+++ y\n@@ -1,3 +1,2 @@\n a\n-b\n c");
        assert_eq!(unified_diff(&["a\n"], &["a\n"], "x", "y"), "");
        assert_eq!(
            splitlines_keepends("a\r\nb\rc\x0bd"),
            vec!["a\r\n", "b\r", "c\x0b", "d"]
        );
    }
}
