//! A small reader of Python source for the command guard (#12361).
//!
//! Why: two guard rules read a Python body as shell text. A splat `*a` became
//! a glob, and a quote in a string or a comment left the shell quoting open.
//! What: [`lex`] cuts a body into names, `*` runs, newlines and other marks,
//! with strings and comments left out. [`blank_splats`] and
//! [`starts_no_program`] answer from those marks. Neither checks that parens
//! match, because the DELETE rule passes text with its parens blanked.
//!
//! Fail closed: a body [`lex`] cannot read in full gives `None` or `false`,
//! and the caller keeps its refusal.
//! Test: `pm_guard_python_text_tests.rs`.

/// How deep f-string fields may nest before the body counts as unread.
const MAX_FIELD_DEPTH: usize = 8;

/// Modules an edit script may import and still start no program. `sys` and
/// `string` are left out: both reach a module or an attribute by a string.
const TEXT_MODULES: &[&str] = &["difflib", "io", "json", "pathlib", "re", "textwrap"];

/// Names that start a program, load a module, run text as code or look a name
/// up by a string.
const REACHING_NAMES: &[&str] = &[
    "breakpoint",
    "builtins",
    "compile",
    "eval",
    "exec",
    "getattr",
    "globals",
    "help",
    "importlib",
    "locals",
    "modules",
    "nt",
    "os",
    "popen",
    "posix",
    "subprocess",
    "sys",
    "system",
    "vars",
];

/// What one mark of a Python body is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// An identifier, a keyword or a number.
    Name,
    /// A run of `*` outside a string: a splat, a product or a power.
    Stars,
    /// The end of a source line, or a `;`.
    LineEnd,
    /// The start of an f-string replacement field.
    Field,
}

/// One mark and its byte range in the body.
#[derive(Clone, Copy, Debug)]
struct Mark {
    kind: Kind,
    start: usize,
    end: usize,
}

/// `body` with each `*` operator outside a string and a comment turned into a
/// space, or `None` when the guard cannot read `body` as Python.
///
/// Why: #12361 — the secret-file rule read the varargs `*a` as a glob that can
/// reach a secret file name. Python never globs its own source.
/// What: every other byte stays, so a `*a` in a string (`glob("*a")`, text for
/// `os.system`) is judged as before.
/// Test: `only_a_star_outside_a_string_is_blanked_12361`,
/// `a_body_the_reader_cannot_read_is_none_12361`.
pub(crate) fn blank_splats(body: &str) -> Option<String> {
    let mut out = body.as_bytes().to_vec();
    for mark in lex(body)?.iter().filter(|m| m.kind == Kind::Stars) {
        out[mark.start..mark.end].fill(b' ');
    }
    String::from_utf8(out).ok()
}

/// Whether the guard can read all of `body` and nothing in it can start a
/// program.
///
/// Why: #12361 — in such a body a word like `${org}` is text, and no shell
/// turns it into `curl`.
/// What: `false` unless [`lex`] reads the body, it holds no f-string field,
/// every imported module is one of [`TEXT_MODULES`], and no name is one of
/// [`REACHING_NAMES`], starts with `_` (`__import__`, `_getframe`) or ends
/// with `_frame` (`gi_frame`).
/// Test: `a_text_edit_starts_no_program_12361`,
/// `a_body_that_can_reach_a_program_is_not_inert_12361`.
pub(crate) fn starts_no_program(body: &str) -> bool {
    let Some(marks) = lex(body) else {
        return false;
    };
    // Set between `import`/`from` and the end of the module list.
    let mut in_modules = false;
    for mark in marks {
        match mark.kind {
            Kind::Field => return false,
            Kind::LineEnd => in_modules = false,
            Kind::Stars => {}
            Kind::Name => {
                let name = &body[mark.start..mark.end];
                match name {
                    "import" | "from" => in_modules = !in_modules || name == "from",
                    _ if in_modules && !TEXT_MODULES.contains(&name) => return false,
                    _ if reaches_a_program(name) => return false,
                    _ => {}
                }
            }
        }
    }
    true
}

/// Whether using `name` may start a program. See [`starts_no_program`].
fn reaches_a_program(name: &str) -> bool {
    REACHING_NAMES.contains(&name)
        || (name.starts_with('_') && name.len() > 1)
        || name.ends_with("_frame")
}

/// The marks of `body`, or `None` when the guard cannot read it: an open
/// string or bracket, a byte Python has no use for outside a string, a control
/// byte, or a source encoding other than UTF-8.
fn lex(body: &str) -> Option<Vec<Mark>> {
    let bytes = body.as_bytes();
    let control = |i: usize, b: u8| match b {
        b'\n' | b'\t' => false,
        // A lone CR ends a line for Python and not for this reader.
        b'\r' => bytes.get(i + 1) != Some(&b'\n'),
        _ => b < 0x20 || b == 0x7f,
    };
    if bytes.iter().enumerate().any(|(i, &b)| control(i, b)) || names_another_encoding(body) {
        return None;
    }
    let mut reader = Reader {
        bytes,
        at: 0,
        marks: Vec::new(),
    };
    reader.code(0)?;
    Some(reader.marks)
}

/// Whether a comment in the first two lines names an encoding that is not
/// UTF-8, which changes what every later byte means (PEP 263).
fn names_another_encoding(body: &str) -> bool {
    let other = |rest: &str| {
        rest.strip_prefix([':', '=']).is_some_and(|name| {
            let name = name.split_whitespace().next().unwrap_or_default();
            !name.eq_ignore_ascii_case("utf-8") && !name.eq_ignore_ascii_case("utf8")
        })
    };
    body.lines()
        .take(2)
        .filter_map(|line| line.split_once('#'))
        .any(|(_, comment)| comment.split("coding").skip(1).any(other))
}

/// The walk over one body.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    marks: Vec<Mark>,
}

impl Reader<'_> {
    fn peek(&self, ahead: usize) -> Option<u8> {
        self.bytes.get(self.at + ahead).copied()
    }

    /// Record the next `len` bytes as `kind` and step over them.
    fn mark(&mut self, kind: Kind, len: usize) {
        self.marks.push(Mark {
            kind,
            start: self.at,
            end: self.at + len,
        });
        self.at += len;
    }

    /// How many bytes from here on satisfy `keep`.
    fn run(&self, keep: impl Fn(u8) -> bool) -> usize {
        self.bytes[self.at..]
            .iter()
            .take_while(|&&b| keep(b))
            .count()
    }

    /// Read code: the whole body when `field` is 0, else the f-string field
    /// `field` levels deep, up to and not past the `}`, `:` or `!` that ends
    /// its expression.
    fn code(&mut self, field: usize) -> Option<()> {
        let mut open = 0usize;
        while let Some(b) = self.peek(0) {
            let ends_field = field > 0 && open == 0;
            match b {
                b'}' | b':' if ends_field => return Some(()),
                b'!' if self.peek(1) == Some(b'=') => self.at += 2,
                b'!' if ends_field => return Some(()),
                b'\n' | b';' => self.mark(Kind::LineEnd, 1),
                b'#' if field > 0 => return None,
                b'#' => self.at += self.run(|b| b != b'\n'),
                b'\\' if self.peek(1) == Some(b'\n') => self.at += 2,
                b'\\' if self.peek(1) == Some(b'\r') => self.at += 3,
                b'\'' | b'"' => self.string(false, false, field)?,
                b'*' => self.mark(Kind::Stars, self.run(|b| b == b'*')),
                b'[' | b'{' => {
                    open += 1;
                    self.at += 1;
                }
                b']' | b'}' => {
                    open = open.checked_sub(1)?;
                    self.at += 1;
                }
                // Inside a field a paren hides a `:`; elsewhere the caller may
                // have blanked it, so it is not counted.
                b'(' if field > 0 => {
                    open += 1;
                    self.at += 1;
                }
                b')' if field > 0 => {
                    open = open.checked_sub(1)?;
                    self.at += 1;
                }
                _ if b == b'_' || b.is_ascii_alphanumeric() => self.word(field)?,
                b' ' | b'\t' | b'\r' | b'(' | b')' => self.at += 1,
                b'!' | b'$' | b'?' | b'`' | b'\\' => return None,
                _ if b.is_ascii_punctuation() => self.at += 1,
                _ => return None,
            }
        }
        (field == 0 && open == 0).then_some(())
    }

    /// Read a name or a number, and the string it prefixes, if any.
    fn word(&mut self, field: usize) -> Option<()> {
        let len = self.run(|b| b == b'_' || b.is_ascii_alphanumeric());
        let prefix = &self.bytes[self.at..self.at + len];
        let has = |letter: u8| prefix.iter().any(|b| b.to_ascii_lowercase() == letter);
        let is_prefix =
            len <= 2 && prefix.iter().all(|b| b"rbuftRBUFT".contains(b)) && self.quote_at(len);
        if is_prefix {
            let (raw, formatted) = (has(b'r'), has(b'f') || has(b't'));
            self.at += len;
            return self.string(raw, formatted, field);
        }
        self.mark(Kind::Name, len);
        Some(())
    }

    fn quote_at(&self, ahead: usize) -> bool {
        matches!(self.peek(ahead), Some(b'\'' | b'"'))
    }

    /// Read one string literal from its opening quote past its closing one.
    ///
    /// What: a backslash keeps the next byte from closing the string, in a raw
    /// string too. In a formatted string it does not hide a brace.
    fn string(&mut self, raw: bool, formatted: bool, field: usize) -> Option<()> {
        let quote = self.peek(0)?;
        let triple = self.peek(1) == Some(quote) && self.peek(2) == Some(quote);
        let width = if triple { 3 } else { 1 };
        self.at += width;
        loop {
            let b = self.peek(0)?;
            let closes = b == quote
                && (!triple || (self.peek(1) == Some(quote) && self.peek(2) == Some(quote)));
            match b {
                _ if closes => {
                    self.at += width;
                    return Some(());
                }
                b'\\' if formatted && matches!(self.peek(1), Some(b'{' | b'}')) => self.at += 1,
                // `\N{NAME}` is an escape, not a field.
                b'\\' if formatted && !raw && self.peek(1) == Some(b'N') => return None,
                b'\\' => self.at += 2,
                b'\n' if !triple => return None,
                b'{' | b'}' if formatted && self.peek(1) == Some(b) => self.at += 2,
                b'{' if formatted => self.field(field + 1)?,
                b'}' if formatted => return None,
                _ => self.at += 1,
            }
        }
    }

    /// Read one replacement field from its `{` past its `}`.
    ///
    /// What: a quote, a backslash or a newline in the format spec is unread.
    fn field(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_FIELD_DEPTH {
            return None;
        }
        self.mark(Kind::Field, 1);
        self.code(depth)?;
        if self.peek(0) == Some(b'!') {
            self.at += 1;
            self.at += self.run(|b| b.is_ascii_alphabetic());
        }
        if self.peek(0) == Some(b':') {
            self.at += 1;
            loop {
                match self.peek(0)? {
                    b'}' => break,
                    b'{' => self.field(depth + 1)?,
                    b'\'' | b'"' | b'\\' | b'\n' => return None,
                    _ => self.at += 1,
                }
            }
        }
        (self.peek(0) == Some(b'}')).then(|| self.at += 1)
    }
}

#[cfg(test)]
#[path = "pm_guard_python_text_tests.rs"]
mod tests;
