//! Where a compound command's body starts and ends inside one segment (#14108).
//!
//! Why: the segment splitter cuts at `;`, `&`, `|` and a newline only. zsh (and
//! for some forms bash) starts a body with no such separator before it:
//! `repeat 2 { tee X }`, `for x (a b) { … }`, `if [[ … ]] { … }`,
//! `{ … } always { … }`, `f() { … }`, and `repeat 2 tee X` with no brace at
//! all. The body then sat in the operands of `repeat` or `f()`, and no rule
//! judged it. zsh also ends a body at a `}` glued to a word (`tee X}`), so the
//! rule compared the name `X}`.
//! What: [`cuts`] finds each such start and end. [`with_bodies`] keeps every
//! segment as it was and adds its pieces after it, so a rule that reads the
//! result can only see more commands. [`split_bodies`] replaces a segment by
//! its pieces, for the walker that needs one reading of the grouping. Both
//! change nothing unless the calling rule turned a reading on
//! ([`super::body_reading`]).
//! A standalone `{` anywhere behind a compound head counts as a body, whether
//! or not the head is one zsh accepts: a shape this module does not model is
//! judged as if its body ran.
//! Test: `brace_bodies_tests.rs`; verdicts in
//! `pm_guard_trust_anchor_brace_body_tests.rs`.

use std::borrow::Cow;
use std::collections::HashMap;

use super::body_reading::{self, Reading};
use super::heredoc::HeredocBodies;
use super::shell_groups::is_brace_expansion;

/// Words that may follow the end of a compound command with no separator.
const AFTER_CLOSE: &[&str] = &[
    "always", "then", "else", "elif", "do", "fi", "done", "esac", "end",
];

/// Words that open a compound command a bash `function f` may take as its body.
const OPENERS: &[&str] = &[
    "if", "for", "foreach", "while", "until", "select", "case", "repeat", "[[",
];

/// `segments` of `command`, each followed by the pieces its bodies cut it into.
///
/// `segments` must be sub-slices of `command`; so is every piece.
pub(super) fn with_bodies<'a>(command: &'a str, segments: Vec<&'a str>) -> Vec<&'a str> {
    let reading = body_reading::current();
    if reading == Reading::Separators {
        return segments;
    }
    let Cuts { mut bodies, opened } = cuts(command);
    bodies.extend(opened);
    if reading == Reading::Everything {
        bodies.extend(body_reading::unread_cuts(command));
    }
    bodies.sort_unstable();
    let cuts = bodies;
    let mut out = Vec::with_capacity(segments.len());
    for segment in segments {
        out.push(segment);
        out.extend(pieces(command, segment, &cuts));
    }
    out
}

/// `segments` of `command`, each one a body cuts replaced by its pieces.
pub(super) fn split_bodies<'a>(command: &'a str, segments: Vec<&'a str>) -> Vec<&'a str> {
    if body_reading::current() == Reading::Separators {
        return segments;
    }
    let cuts = cuts(command).bodies;
    let mut out = Vec::with_capacity(segments.len());
    for segment in segments {
        let pieces = pieces(command, segment, &cuts);
        if pieces.is_empty() {
            out.push(segment);
        } else {
            out.extend(pieces);
        }
    }
    out
}

/// The pieces the `cuts` inside `segment` make; empty when none does. A cut
/// with only blanks before it (`; }`) makes no piece.
fn pieces<'a>(command: &'a str, segment: &str, cuts: &[usize]) -> Vec<&'a str> {
    let mut start = segment.as_ptr() as usize - command.as_ptr() as usize;
    let end = start + segment.len();
    let from = cuts.partition_point(|&cut| cut <= start);
    let mut out = Vec::new();
    for &cut in cuts[from..].iter().take_while(|&&cut| cut < end) {
        if !command[start..cut].trim().is_empty() {
            out.push(&command[start..cut]);
            start = cut;
        }
    }
    if !out.is_empty() {
        out.push(&command[start..end]);
    }
    out
}

/// The compound head the current words belong to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    None,
    /// `repeat`: its body follows one word.
    Repeat,
    /// `for`, `foreach`, `select`: its body follows a `( … )` word list.
    For,
    /// `for x in …`: a word list, so only a standalone `{` is a body.
    Words,
    /// `function`, or a name before `()`.
    Function,
    /// `case`: zsh takes `{ … }` for `in … esac`.
    Case,
}

/// An open `{` or subshell `(`.
struct Open {
    brace: bool,
    /// Whether it stands in the condition of an `if`, `while` or `until`, so a
    /// body may follow its close.
    cond: bool,
}

/// The offsets [`cuts`] finds, each list ascending.
#[derive(Default)]
struct Cuts {
    /// Where a body starts or ends.
    bodies: Vec<usize>,
    /// Just past each `{` that opens a group. Some rules read a segment's
    /// first word as its program and do not look past a `{`.
    opened: Vec<usize>,
}

/// The walk behind [`cuts`].
struct Walk<'a> {
    command: &'a str,
    bytes: &'a [u8],
    /// [`matched_parens`].
    parens: HashMap<usize, usize>,
    /// A `[[` had no `]]` after it, so no later one has.
    no_test_end: bool,
    open: Vec<Open>,
    head: Head,
    /// The next word is a program or a reserved word.
    at_command: bool,
    /// The head is complete: the next word starts its body.
    ready: bool,
    /// Between `if`/`while`/`until`/`elif` and its body.
    cond: bool,
    /// The previous word closed a compound command.
    closed: bool,
    /// The next word is a redirection's target.
    target: bool,
    cuts: Cuts,
}

/// Where the bodies of `command` start and end with no separator there.
///
/// What: one pass over the words. Quoted text, here-document data, comments,
/// `$( … )`, backticks, `${ … }`, brace expansions and `{}` cut nothing; a
/// substitution's own body is judged by the rules that lift it.
/// Test: `each_body_form_is_cut_14108`, `text_that_is_no_body_is_not_cut_14108`,
/// `an_apostrophe_in_data_or_a_comment_cuts_nothing_14108`.
fn cuts(command: &str) -> Cuts {
    crate::commands::pm_guard_work_budget::spend(command.len());
    let text = without_heredoc_data(command);
    let mut walk = Walk {
        command: &text,
        bytes: text.as_bytes(),
        parens: matched_parens(text.as_bytes()),
        no_test_end: false,
        open: Vec::new(),
        head: Head::None,
        at_command: true,
        ready: false,
        cond: false,
        closed: false,
        target: false,
        cuts: Cuts::default(),
    };
    let mut i = 0;
    while i < walk.bytes.len() {
        i = walk.step(i);
    }
    walk.cuts
}

/// `command` with each here-document body no shell runs blanked, offsets kept.
pub(super) fn without_heredoc_data(command: &str) -> Cow<'_, str> {
    if !command.contains("<<") {
        return Cow::Borrowed(command);
    }
    let bodies = HeredocBodies::scan(command);
    let bytes = command.bytes().enumerate();
    let blanked = bytes.map(|(i, b)| {
        if bodies.suppresses_separator(i) {
            b' '
        } else {
            b
        }
    });
    String::from_utf8(blanked.collect()).map_or(Cow::Borrowed(command), Cow::Owned)
}

/// Each unquoted `(` that closes, with the offset after its `)`.
fn matched_parens(bytes: &[u8]) -> HashMap<usize, usize> {
    let (mut found, mut open, mut j) = (HashMap::new(), Vec::new(), 0);
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 1,
            b'\'' | b'"' => {
                j = quote_end(bytes, j);
                continue;
            }
            b'(' => open.push(j),
            b')' => {
                if let Some(at) = open.pop() {
                    found.insert(at, j + 1);
                }
            }
            _ => {}
        }
        j += 1;
    }
    found
}

/// The offset after the string the quote at `i` opens; just past the quote
/// when it never closes, so an apostrophe in prose hides nothing.
pub(super) fn quote_end(bytes: &[u8], i: usize) -> usize {
    let mut j = i + 1;
    while j < bytes.len() {
        if bytes[j] == bytes[i] {
            return j + 1;
        }
        j += if bytes[j] == b'\\' && bytes[i] == b'"' {
            2
        } else {
            1
        };
    }
    i + 1
}

impl Walk<'_> {
    fn at(&self, i: usize) -> u8 {
        self.bytes.get(i).copied().unwrap_or(b'\n')
    }

    /// Read the token at `i`; the offset after it.
    fn step(&mut self, i: usize) -> usize {
        match self.at(i) {
            b' ' | b'\t' | b'\r' => i + 1,
            b'\\' if self.at(i + 1) == b'\n' => i + 2,
            b'&' if self.at(i + 1) == b'>' => self.redirect(i + 1),
            b'\n' | b';' | b'&' | b'|' => {
                self.head = Head::None;
                self.at_command = true;
                (self.ready, self.closed, self.target) = (false, false, false);
                i + 1
            }
            b'#' => self.command[i..]
                .find('\n')
                .map_or(self.bytes.len(), |n| i + n),
            b'<' | b'>' if self.at(i + 1) == b'(' => self.word(i),
            b'<' | b'>' => self.redirect(i),
            b'(' => self.paren(i),
            b')' => {
                // Any other `)` ends a `case` arm's pattern.
                if let Some(open) = self.open.pop_if(|open| !open.brace) {
                    self.cond = open.cond;
                    self.ready = open.cond;
                }
                self.at_command = true;
                self.head = Head::None;
                i + 1
            }
            b'}' if self.closes(i) => self.close(i),
            b'{' if self.opens(i) => self.open_brace(i),
            _ => self.word(i),
        }
    }

    /// Skip a redirection operator; its target is the next word.
    fn redirect(&mut self, i: usize) -> usize {
        // `if (a) 2>/dev/null` redirects the subshell; `repeat 2 >f tee x` is a body.
        if std::mem::take(&mut self.ready) && matches!(self.head, Head::Repeat | Head::For) {
            self.start_body(i);
        }
        self.target = true;
        let len = self.bytes[i..]
            .iter()
            .take_while(|b| b"<>&|!-".contains(b))
            .count();
        i + len
    }

    /// Whether the `{` at `i` opens a body or a brace group.
    fn opens(&self, i: usize) -> bool {
        let next = self.at(i + 1);
        if next.is_ascii_whitespace() {
            return self.at_command || self.ready || self.cond || self.head != Head::None;
        }
        // zsh rejects `{{`; it is judged as two groups.
        if next == b'{' {
            return self.at_command || self.ready;
        }
        let word = self.command[i..]
            .split(|c: char| c.is_whitespace() || ";&|()<>".contains(c))
            .next()
            .unwrap_or("");
        (self.at_command || self.ready || self.head == Head::Case)
            && next != b'}'
            && !is_brace_expansion(word)
    }

    /// Open the `{` at `i`.
    fn open_brace(&mut self, i: usize) -> usize {
        let body = self.ready || !self.at_command;
        if body {
            self.start_body(i);
        }
        // zsh reads `{tee` as `{ tee`.
        if !self.at(i + 1).is_ascii_whitespace() {
            self.cuts.bodies.push(i + 1);
        } else {
            self.cuts.opened.push(i + 1);
        }
        self.open.push(Open {
            brace: true,
            cond: std::mem::take(&mut self.cond),
        });
        self.at_command = true;
        i + 1
    }

    /// Cut at `i`, where a head's body starts.
    fn start_body(&mut self, i: usize) {
        self.cuts.bodies.push(i);
        self.head = Head::None;
        self.at_command = true;
        (self.ready, self.cond) = (false, false);
    }

    /// Whether the `}` at `i` closes the innermost group. zsh closes at one
    /// glued to the word before it.
    fn closes(&self, i: usize) -> bool {
        self.open.last().is_some_and(|open| open.brace)
            && (self.at(i + 1).is_ascii_whitespace() || b";&|)}<>".contains(&self.at(i + 1)))
    }

    /// Close the group the `}` at `i` ends.
    fn close(&mut self, i: usize) -> usize {
        self.cuts.bodies.push(i);
        self.cond = self.open.pop().is_some_and(|open| open.cond);
        self.ready = self.cond;
        self.head = Head::None;
        (self.at_command, self.closed, self.target) = (false, true, false);
        i + 1
    }

    /// Read the `(` at `i`.
    fn paren(&mut self, i: usize) -> usize {
        let glued = i > 0 && !self.bytes[i - 1].is_ascii_whitespace();
        let close = self.matching(i);
        let empty = close.is_some_and(|at| self.command[i + 1..at - 1].trim().is_empty());
        if self.ready {
            self.start_body(i);
        }
        if self.head != Head::For && self.at_command && !empty && self.at(i + 1) != b'(' {
            self.open.push(Open {
                brace: false,
                cond: std::mem::take(&mut self.cond),
            });
            return i + 1;
        }
        let Some(close) = close else {
            return i + 1;
        };
        if self.head == Head::For {
            self.ready = true;
        } else if self.at_command && !empty {
            // `(( … ))`
            self.ready = self.cond;
        } else if empty && !(glued && self.bytes[i - 1] == b'=') {
            self.head = Head::Function;
            self.ready = true;
        }
        self.at_command = false;
        close
    }

    /// The offset after the `)` that matches the `(` at `i`.
    fn matching(&self, i: usize) -> Option<usize> {
        self.parens.get(&i).copied()
    }

    /// Read the word at `i`.
    fn word(&mut self, i: usize) -> usize {
        let end = self.word_end(i);
        let text = &self.command[i..end];
        if std::mem::take(&mut self.target) {
            return end;
        }
        let closed = std::mem::take(&mut self.closed);
        // `2>` is a redirection, read at its operator.
        if matches!(self.at(end), b'<' | b'>') && text.bytes().all(|b| b.is_ascii_digit()) {
            self.closed = closed;
            return end;
        }
        if self.ready
            || closed && AFTER_CLOSE.contains(&text)
            || self.head == Head::Function && OPENERS.contains(&text)
        {
            self.start_body(i);
        }
        if !self.at_command {
            match self.head {
                Head::Repeat => self.ready = true,
                Head::For if text == "in" => self.head = Head::Words,
                Head::Case if text == "in" => {
                    self.head = Head::None;
                    self.at_command = true;
                }
                _ => {}
            }
            return end;
        }
        match text {
            "!" | "time" | "coproc" => return end,
            "if" | "while" | "until" | "elif" => {
                self.cond = true;
                return end;
            }
            "then" | "do" | "else" => {
                self.cond = false;
                return end;
            }
            "fi" | "done" | "esac" | "end" => self.closed = true,
            // The try block is closed; its `{ … }` follows.
            "always" if closed => self.ready = true,
            "repeat" => self.head = Head::Repeat,
            "for" | "foreach" | "select" => self.head = Head::For,
            "function" => self.head = Head::Function,
            "case" => self.head = Head::Case,
            "[[" => {
                self.at_command = false;
                let Some(close) = self.test_end(end) else {
                    return end;
                };
                self.ready = self.cond;
                return close;
            }
            _ => {}
        }
        self.at_command = false;
        end
    }

    /// The offset after the ` ]]` that ends a `[[` test.
    fn test_end(&mut self, from: usize) -> Option<usize> {
        let mut j = from;
        while !self.no_test_end && j < self.bytes.len() {
            match self.bytes[j] {
                b'\\' => j += 1,
                b'\'' | b'"' => {
                    j = quote_end(self.bytes, j);
                    continue;
                }
                b']' if self.at(j + 1) == b']' && self.bytes[j - 1].is_ascii_whitespace() => {
                    return Some(j + 2);
                }
                _ => {}
            }
            j += 1;
        }
        self.no_test_end = true;
        None
    }

    /// The offset after the word that starts at `i`: up to an unquoted blank or
    /// operator, or a `}` that closes a group.
    fn word_end(&self, i: usize) -> usize {
        let (mut braces, mut parameters, mut j) = (0usize, 0usize, i);
        while j < self.bytes.len() {
            let b = self.bytes[j];
            match b {
                b'\\' => j += 1,
                b'\'' | b'"' => {
                    j = quote_end(self.bytes, j);
                    continue;
                }
                b'$' | b'<' | b'>' if self.at(j + 1) == b'(' => {
                    if let Some(close) = self.matching(j + 1) {
                        j = close;
                        continue;
                    }
                    j += 1;
                }
                b'$' if self.at(j + 1) == b'{' => {
                    parameters += 1;
                    j += 1;
                }
                b'`' => {
                    let close = self.command[j + 1..].find('`');
                    j += close.map_or(0, |n| n + 1);
                }
                b'}' if parameters > 0 => parameters -= 1,
                _ if parameters > 0 => {}
                b'{' => braces += 1,
                b'}' if braces > 0 => braces -= 1,
                b'}' if j > i && self.closes(j) => return j,
                _ if b.is_ascii_whitespace() || b";&|()<>".contains(&b) => return j.max(i + 1),
                _ => {}
            }
            j += 1;
        }
        self.bytes.len()
    }
}

#[cfg(test)]
#[path = "brace_bodies_tests.rs"]
mod tests;
