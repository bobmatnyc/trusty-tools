//! A small backtracking matcher with Python `re` semantics, for the pane
//! maskers (`dashboard_pane.py`, `dashboard_mask.py`).
//!
//! Why: the crate takes no `regex` dependency (#9171 A1), and the maskers'
//! patterns use lookahead, lookbehind, lazy bounded repeats and `(?i)`, so a
//! span must be found exactly where Python's backtracking engine finds it.
//! What: a node list ([`Node`]) tried in `re`'s order (greedy longest first,
//! lazy shortest first, an optional item present first, alternatives left
//! to right) over code points, as Python indexes a `str`; [`finditer`] and
//! [`sub`] scan as `re.finditer` / `re.sub` do. `\b`, `\w` and `\s` are
//! Python's Unicode classes; [`ci`] is `(?i)`'s fold for an ASCII letter.
//! Test: `pane_matches_python_goldens`, `pane_tail_matches_python_goldens` and the unit
//! tests below.
// #12299: W4b slice 3.

use std::cell::Cell;

use crate::pystr::is_word;

/// Steps every masking unit may spend whatever its length.
pub(crate) const STEPS_BASE: usize = 1 << 20;
/// Further steps per character of the masking unit.
pub(crate) const STEPS_PER_CHAR: usize = 256;

/// The step budget ran out: whether the pattern matches is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Exhausted;

/// Why: Python's `re` has no work bound, so one line can make a masker
/// backtrack for minutes (#12299).
/// What: a step count shared by every scan of one masking unit; [`m`]
/// spends one per node tried plus the characters each repeat or quoted
/// value reads, and once it is spent every match attempt fails and the scan
/// reports [`Exhausted`].
/// Test: `a_key_run_line_finishes_and_is_redacted`,
/// `budget_runs_out_and_stays_out`.
#[derive(Debug)]
pub(crate) struct Budget {
    left: Cell<usize>,
    out: Cell<bool>,
}

impl Budget {
    /// [`STEPS_BASE`] plus [`STEPS_PER_CHAR`] for each of `chars`.
    pub(crate) fn for_chars(chars: usize) -> Self {
        Self::new(STEPS_BASE.saturating_add(STEPS_PER_CHAR.saturating_mul(chars)))
    }

    /// Exactly `steps` steps.
    fn new(steps: usize) -> Self {
        Self {
            left: Cell::new(steps),
            out: Cell::new(false),
        }
    }

    /// Takes `n` steps; `false` (and spent for good) when fewer are left.
    fn spend(&self, n: usize) -> bool {
        match self.left.get().checked_sub(n) {
            Some(rest) if !self.out.get() => {
                self.left.set(rest);
                true
            }
            _ => {
                self.left.set(0);
                self.out.set(true);
                false
            }
        }
    }

    /// `Err(Exhausted)` once a spend has failed.
    fn check(&self) -> Result<(), Exhausted> {
        if self.out.get() {
            Err(Exhausted)
        } else {
            Ok(())
        }
    }

    /// Steps left.
    #[cfg(test)]
    pub(crate) fn left(&self) -> usize {
        self.left.get()
    }
}

/// A character class.
pub(crate) type Cls = fn(char) -> bool;

/// Unbounded repeat.
pub(crate) const MANY: usize = usize::MAX;

/// One pattern element.
#[derive(Debug, Clone)]
pub(crate) enum Node {
    /// A literal, matched exactly.
    Lit(&'static str),
    /// A literal under `(?i)`; written in lower case.
    LitI(&'static str),
    /// `cls{min,max}`, greedy.
    Rep(Cls, usize, usize),
    /// `cls{min,max}?`, lazy.
    Lazy(Cls, usize, usize),
    /// `(?:a|b|...)`.
    Alt(Vec<Vec<Node>>),
    /// `(?:...)?`, greedy.
    Opt(Vec<Node>),
    /// A capture group, 0-based (`\1` is group 0).
    Group(usize, Vec<Node>),
    /// `\b`.
    Wb,
    /// `(?<!cls)`.
    NotBehind(Cls),
    /// `(?!cls)`.
    NotAhead(Cls),
    /// `(?=...)`.
    Ahead(Vec<Node>),
    /// `q(?:[^q\\\n]|\\.)*q`: a quoted value with backslash escapes. A unit
    /// never starts with `q`, so the greedy scan is the only match.
    Quoted(char),
}

/// `(?i)` equality of a lower-case ASCII pattern letter with `c`, with
/// Python's extra folds (`İ`/`ı` for `i`, KELVIN SIGN for `k`, long s for `s`).
pub(crate) fn ci(p: char, c: char) -> bool {
    c.to_ascii_lowercase() == p
        || matches!(
            (p, c),
            ('i', '\u{130}' | '\u{131}') | ('k', '\u{212a}') | ('s', '\u{17f}')
        )
}

/// `(?i)[A-Za-z]`: an ASCII letter or one of the four characters that fold
/// to one.
pub(crate) fn ci_alpha(c: char) -> bool {
    c.is_ascii_alphabetic() || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}

/// The group spans of one match, in characters.
pub(crate) type Caps = Vec<Option<(usize, usize)>>;

type K<'k> = &'k mut dyn FnMut(usize, &mut Caps) -> bool;

/// Why: the matcher itself, one node at a time in `re`'s order.
/// What: `true` when `nodes` match at `pos` and the continuation `k`
/// accepts the end; every call spends a step of `b` (a repeat or quoted
/// value also its length) and fails once `b` is spent.
/// Test: `greedy_repeat_backtracks_for_the_rest`, `budget_runs_out_and_stays_out`.
fn m(nodes: &[Node], t: &[char], pos: usize, caps: &mut Caps, b: &Budget, k: K<'_>) -> bool {
    // See #12299: a step bound; Python's `re` has none.
    if !b.spend(1) {
        return false;
    }
    let Some((first, rest)) = nodes.split_first() else {
        return k(pos, caps);
    };
    match first {
        Node::Lit(s) => match lit_len(t, pos, s, |p, c| p == c) {
            Some(n) => m(rest, t, pos + n, caps, b, k),
            None => false,
        },
        Node::LitI(s) => match lit_len(t, pos, s, |p, c| {
            if p.is_ascii_alphabetic() {
                ci(p, c)
            } else {
                p == c
            }
        }) {
            Some(n) => m(rest, t, pos + n, caps, b, k),
            None => false,
        },
        Node::Rep(cls, min, max) => {
            let n = run(t, pos, *cls, *max);
            b.spend(n) && n >= *min && (*min..=n).rev().any(|j| m(rest, t, pos + j, caps, b, k))
        }
        Node::Lazy(cls, min, max) => {
            let n = run(t, pos, *cls, *max);
            b.spend(n) && n >= *min && (*min..=n).any(|j| m(rest, t, pos + j, caps, b, k))
        }
        Node::Alt(alts) => alts
            .iter()
            .any(|a| m(a, t, pos, caps, b, &mut |p, c| m(rest, t, p, c, b, k))),
        Node::Opt(inner) => {
            m(inner, t, pos, caps, b, &mut |p, c| m(rest, t, p, c, b, k))
                || m(rest, t, pos, caps, b, k)
        }
        Node::Group(g, inner) => m(inner, t, pos, caps, b, &mut |p, c| {
            let old = c[*g];
            c[*g] = Some((pos, p));
            if m(rest, t, p, c, b, k) {
                return true;
            }
            c[*g] = old;
            false
        }),
        Node::Wb => {
            let before = pos > 0 && is_word(t[pos - 1]);
            let after = t.get(pos).is_some_and(|c| is_word(*c));
            before != after && m(rest, t, pos, caps, b, k)
        }
        Node::NotBehind(cls) => !(pos > 0 && cls(t[pos - 1])) && m(rest, t, pos, caps, b, k),
        Node::NotAhead(cls) => !t.get(pos).is_some_and(|c| cls(*c)) && m(rest, t, pos, caps, b, k),
        Node::Ahead(inner) => {
            let mut scratch = caps.clone();
            m(inner, t, pos, &mut scratch, b, &mut |_, _| true) && m(rest, t, pos, caps, b, k)
        }
        Node::Quoted(q) => match quoted(t, pos, *q) {
            Ok(end) => b.spend(end - pos) && m(rest, t, end, caps, b, k),
            Err(read) => {
                b.spend(read);
                false
            }
        },
    }
}

/// The length of literal `s` at `pos` under `eq`, if it is there.
fn lit_len(t: &[char], pos: usize, s: &str, eq: impl Fn(char, char) -> bool) -> Option<usize> {
    let mut n = 0;
    for p in s.chars() {
        if !t.get(pos + n).is_some_and(|c| eq(p, *c)) {
            return None;
        }
        n += 1;
    }
    Some(n)
}

/// The run of `cls` characters from `pos`, at most `max` long.
fn run(t: &[char], pos: usize, cls: Cls, max: usize) -> usize {
    t.get(pos..)
        .map_or(0, |r| r.iter().take(max).take_while(|c| cls(**c)).count())
}

/// The end of a [`Node::Quoted`] value starting at `pos`, or, when there
/// is none, how many characters were read to find that out.
fn quoted(t: &[char], pos: usize, q: char) -> Result<usize, usize> {
    if t.get(pos) != Some(&q) {
        return Err(0);
    }
    let mut i = pos + 1;
    loop {
        match t.get(i).copied() {
            Some(c) if c == q => return Ok(i + 1),
            None | Some('\n') => return Err(i - pos),
            Some('\\') => match t.get(i + 1) {
                Some(n) if *n != '\n' => i += 2,
                _ => return Err(i - pos),
            },
            Some(_) => i += 1,
        }
    }
}

/// A compiled pattern: its nodes and group count.
#[derive(Debug, Clone)]
pub(crate) struct Pattern {
    pub(crate) nodes: Vec<Node>,
    pub(crate) groups: usize,
}

/// One match: its span and its groups.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Match {
    /// First character.
    pub(crate) start: usize,
    /// One past the last character.
    pub(crate) end: usize,
    /// Group spans, `\1` first.
    pub(crate) caps: Caps,
}

impl Match {
    /// The text of group `g` (0-based), `""` when it did not take part.
    pub(crate) fn group(&self, t: &[char], g: usize) -> String {
        self.caps
            .get(g)
            .copied()
            .flatten()
            .map_or_else(String::new, |(a, b)| t[a..b].iter().collect())
    }
}

/// `pattern.match(text, pos)`: the match starting at `start`, if any;
/// [`Exhausted`] when `b` ran out first, which is neither answer.
pub(crate) fn match_at(
    p: &Pattern,
    t: &[char],
    start: usize,
    b: &Budget,
) -> Result<Option<Match>, Exhausted> {
    let mut caps: Caps = vec![None; p.groups];
    let mut found = None;
    m(&p.nodes, t, start, &mut caps, b, &mut |end, c| {
        found = Some((end, c.clone()));
        true
    });
    b.check()?;
    Ok(found.map(|(end, caps)| Match { start, end, caps }))
}

/// Why: `re.finditer`, under a step budget (#12299).
/// What: every non-overlapping match, left to right, or [`Exhausted`] when
/// `b` runs out before the scan ends.
/// Test: `sub_replaces_left_to_right_without_overlap`, `budget_runs_out_and_stays_out`.
pub(crate) fn finditer(p: &Pattern, t: &[char], b: &Budget) -> Result<Vec<Match>, Exhausted> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos <= t.len() {
        match match_at(p, t, pos, b)? {
            Some(mt) => {
                pos = if mt.end > mt.start {
                    mt.end
                } else {
                    mt.end + 1
                };
                out.push(mt);
            }
            None => pos += 1,
        }
    }
    Ok(out)
}

/// `re.sub(pattern, repl, text)` with `repl` a function of the match;
/// [`Exhausted`] when `b` runs out.
pub(crate) fn sub(
    p: &Pattern,
    text: &str,
    b: &Budget,
    repl: impl Fn(&Match, &[char]) -> String,
) -> Result<String, Exhausted> {
    let t: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for mt in finditer(p, &t, b)? {
        out.extend(&t[last..mt.start]);
        out.push_str(&repl(&mt, &t));
        last = mt.end;
    }
    out.extend(&t[last..]);
    Ok(out)
}

/// Why: a regression test for a runaway match must fail, not hang.
/// What: runs `f` on its own thread and returns its value, or panics when it
/// has not finished within `secs` seconds (the thread is left running).
/// Test: `a_key_run_line_finishes_and_is_redacted`.
#[cfg(test)]
pub(crate) fn finishes_within<T: Send + 'static>(
    secs: u64,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(f()));
    rx.recv_timeout(std::time::Duration::from_secs(secs))
        .unwrap_or_else(|e| panic!("not finished within {secs} s: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pat(nodes: Vec<Node>, groups: usize) -> Pattern {
        Pattern { nodes, groups }
    }

    /// `(?i)a[ \t]*:[ \t]*[^\n]+` must give back one blank so the value
    /// matches, as Python's engine does.
    #[test]
    fn greedy_repeat_backtracks_for_the_rest() {
        let blank: Cls = |c| c == ' ';
        let p = pat(
            vec![
                Node::Group(
                    0,
                    vec![
                        Node::LitI("a"),
                        Node::Rep(blank, 0, MANY),
                        Node::Lit(":"),
                        Node::Rep(blank, 0, MANY),
                    ],
                ),
                Node::Rep(|c| c != '\n', 1, MANY),
            ],
            1,
        );
        let t: Vec<char> = "A:  ".chars().collect();
        let mt = match_at(&p, &t, 0, &big())
            .expect("in budget")
            .expect("matches");
        assert_eq!((mt.end, mt.group(&t, 0)), (4, "A: ".to_owned()));
    }

    #[test]
    fn lazy_repeat_takes_the_shortest_and_folds_follow_python() {
        let w: Cls = is_word;
        let p = pat(vec![Node::Lazy(w, 0, 64), Node::LitI("key")], 0);
        let t: Vec<char> = "my\u{212a}ey_key".chars().collect();
        let end = match_at(&p, &t, 0, &big()).map(|x| x.map(|y| y.end));
        assert_eq!(end, Ok(Some(5)));
        assert!(ci('i', '\u{131}') && ci('s', '\u{17f}') && !ci('e', '\u{e9}'));
    }

    #[test]
    fn quoted_value_honours_escapes_and_stops_at_a_newline() {
        let t: Vec<char> = r#""a\"b" "c\"#.chars().collect();
        assert_eq!(quoted(&t, 0, '"'), Ok(6));
        assert_eq!(quoted(&t, 7, '"'), Err(2));
        let nl: Vec<char> = "\"a\nb\"".chars().collect();
        assert_eq!(quoted(&nl, 0, '"'), Err(2));
    }

    #[test]
    fn sub_replaces_left_to_right_without_overlap() {
        let p = pat(vec![Node::Rep(|c| c == 'a', 2, MANY)], 0);
        let got = sub(&p, "aaa b aa a", &big(), |_, _| "X".to_owned());
        assert_eq!(got, Ok("X b X a".to_owned()));
    }

    fn big() -> Budget {
        Budget::for_chars(0)
    }

    /// A spent budget is `Exhausted`, never "no match", and stays spent.
    #[test]
    fn budget_runs_out_and_stays_out() {
        let p = pat(vec![Node::Rep(|c| c == 'a', 1, MANY), Node::Lit("b")], 0);
        let t: Vec<char> = "aaaa".chars().collect();
        let roomy = Budget::new(100);
        assert_eq!(finditer(&p, &t, &roomy), Ok(vec![]));
        let tight = Budget::new(5);
        assert_eq!(finditer(&p, &t, &tight), Err(Exhausted));
        assert_eq!(match_at(&p, &['b'], 0, &tight), Err(Exhausted));
        assert_eq!(tight.left(), 0);
    }
}
