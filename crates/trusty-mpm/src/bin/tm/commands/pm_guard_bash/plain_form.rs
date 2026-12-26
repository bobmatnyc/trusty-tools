//! The plain form of a command: words first, then redirections.
//!
//! Why: a shell takes the redirections out of a simple command wherever they
//! stand and runs the first word left. The rules read words in source order, so
//! each would need its own redirection reader. One text step gives all of them
//! the same order.
//! What: [`plain_form`] reads a command once, left to right, with its own quote
//! and nesting state, and writes it again with the redirections of each simple
//! command behind its last word. Comments and `coproc` are left out. It goes
//! into subshells, `$( … )`, backticks, `<( … )`, and here-document bodies that
//! a shell runs or expands. Text in quotes stays as written, bar the
//! substitutions a shell runs in it. The result is only judged beside the
//! command as written ([`super::plain_reading`]), never run.
//! FAIL-CLOSED: text this scan cannot follow is [`Unread`], never a guess.
//! Test: `plain_form_tests.rs`.

use super::plain_words::{Kind, Simple, assignment, empty_parens, has_sign, is_opener, unquoted};

// Split out for the 500-SLOC cap.
#[path = "plain_redirects.rs"]
mod plain_redirects;
#[path = "plain_tokens.rs"]
mod plain_tokens;

use plain_redirects::{Doc, is_prefix};

/// The scan met a quote, substitution, test, `case` or group that does not
/// close, a here-document delimiter it cannot read, or nesting past [`DEPTH`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Unread;

/// How a coprocess is read. bash takes a name in front of a compound command;
/// zsh runs that word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Form {
    /// The word after `coproc` is the program.
    Plain,
    /// A word between `coproc` and a compound command is the coprocess's name.
    Named,
}

/// The deepest nesting followed. The rules' own caps are lower.
const DEPTH: usize = 64;

/// Words after which a command still starts.
const LEADS: &[&str] = &[
    "!", "time", "if", "then", "else", "elif", "do", "while", "until", "{",
];

/// `command` in its plain form; `None` when that is the command itself, as it is
/// without a sign of another form ([`has_sign`]).
/// Test: `every_sign_of_another_form_starts_the_scan`.
pub(super) fn plain_form(command: &str, form: Form) -> Result<Option<String>, Unread> {
    if !has_sign(command) {
        return Ok(None);
    }
    crate::commands::pm_guard_work_budget::spend(command.len());
    let plain = Scan::read(command, form, 0)?;
    Ok((plain != command).then_some(plain))
}

struct Scan<'a> {
    text: &'a str,
    at: usize,
    form: Form,
    depth: usize,
    docs: Vec<Doc>,
    /// Where the line that opened [`Self::docs`] starts.
    line: usize,
    /// A coprocess's name and the blanks behind it were just stepped over: the
    /// next piece has one blank in front of it.
    parted: bool,
}

/// Whether `byte` ends a word outside quotes.
fn ends_word(byte: u8) -> bool {
    b" \t\r\n;&|<>()".contains(&byte)
}

impl<'a> Scan<'a> {
    /// The plain form of `text`, a whole command.
    fn read(text: &'a str, form: Form, depth: usize) -> Result<String, Unread> {
        let mut scan = Scan {
            text,
            at: 0,
            form,
            depth,
            docs: Vec::new(),
            line: 0,
            parted: false,
        };
        scan.list(None)
    }

    fn peek(&self) -> Option<u8> {
        self.byte(self.at)
    }

    fn byte(&self, at: usize) -> Option<u8> {
        self.text.as_bytes().get(at).copied()
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.at..).unwrap_or("")
    }

    /// The next `len` bytes, consumed.
    fn take(&mut self, len: usize) -> &'a str {
        let from = self.at;
        self.at = (from + len).min(self.text.len());
        self.text.get(from..self.at).unwrap_or("")
    }

    /// The next character, consumed.
    fn char(&mut self) -> &'a str {
        let len = self.rest().chars().next().map_or(0, char::len_utf8);
        self.take(len)
    }

    /// Enter one more level, or fail at the cap.
    fn deeper(&mut self) -> Result<(), Unread> {
        self.depth += 1;
        if self.depth > DEPTH {
            Err(Unread)
        } else {
            Ok(())
        }
    }

    /// Blanks and `\`-newline continuations.
    fn blanks(&mut self) -> &'a str {
        let from = self.at;
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r') => self.at += 1,
                Some(b'\\') if self.byte(self.at + 1) == Some(b'\n') => self.at += 2,
                _ => return &self.text[from..self.at],
            }
        }
    }

    /// The word of plain text at the cursor, not consumed.
    fn bare(&self) -> &'a str {
        let rest = self.rest();
        let end = rest.bytes().position(ends_word).unwrap_or(rest.len());
        &rest[..end]
    }

    /// The comment at the cursor, consumed; its newline stays.
    fn comment(&mut self) -> &'a str {
        let rest = self.rest();
        self.take(rest.find('\n').unwrap_or(rest.len()))
    }

    /// Read commands up to the live byte `close`, which stays unread, or to
    /// the end of the text.
    fn list(&mut self, close: Option<u8>) -> Result<String, Unread> {
        self.deeper()?;
        let mut out = String::new();
        let mut cmd = Simple::default();
        // How many `case` commands are open here.
        let mut cases = 0usize;
        loop {
            let blanks = self.blanks();
            let parted = std::mem::take(&mut self.parted);
            let lead = if parted { " " } else { blanks };
            let Some(byte) = self.peek() else {
                if close.is_some() || cases > 0 {
                    return Err(Unread);
                }
                cmd.end(&mut out, lead);
                break;
            };
            if Some(byte) == close {
                cmd.end(&mut out, lead);
                break;
            }
            let redirect = byte == b'&' && self.byte(self.at + 1) == Some(b'>');
            match byte {
                b'#' => {
                    // A comment is no part of any command, and no quote or
                    // bracket in it opens one.
                    self.comment();
                }
                b'\n' => {
                    cmd.end(&mut out, lead);
                    self.newline(&mut out)?;
                }
                b';' | b'|' | b'&' if !redirect => {
                    cmd.end(&mut out, lead);
                    let arm_ends = [";;&", ";;", ";&", ";|"];
                    let found = arm_ends.iter().find(|op| self.rest().starts_with(**op));
                    match found.filter(|_| cases > 0) {
                        Some(op) => {
                            out.push_str(self.take(op.len()));
                            cases -= usize::from(self.pattern(&mut out)?);
                        }
                        None => {
                            let twice = self.byte(self.at + 1) == Some(byte);
                            let len = if twice || self.rest().starts_with("|&") {
                                2
                            } else {
                                1
                            };
                            out.push_str(self.take(len));
                        }
                    }
                }
                b')' => {
                    cmd.end(&mut out, lead);
                    out.push_str(self.take(1));
                }
                _ => {
                    // The last arm may end without `;;`.
                    if cases > 0 && cmd.starts() && self.bare() == "esac" {
                        cases -= 1;
                    }
                    if self.piece(lead, &mut cmd, &mut out)? {
                        cmd.end(&mut out, "");
                        cases += 1;
                        cases -= usize::from(self.pattern(&mut out)?);
                    }
                }
            }
        }
        self.depth -= 1;
        Ok(out)
    }

    /// Read one word, group or redirection into `cmd`. `true` when it was the
    /// head of a `case`, so a pattern follows.
    fn piece(&mut self, lead: &str, cmd: &mut Simple, out: &mut String) -> Result<bool, Unread> {
        let next = self.byte(self.at + 1);
        match self.peek() {
            Some(b'<' | b'>') if next != Some(b'(') => {
                let text = self.redirect("", cmd)?;
                cmd.push(lead, text, Kind::Redirect);
                return Ok(false);
            }
            Some(b'&') => {
                let text = self.redirect("", cmd)?;
                cmd.push(lead, text, Kind::Redirect);
                return Ok(false);
            }
            Some(b'(') => {
                let (text, kind) = self.paren(cmd)?;
                cmd.push(lead, text, kind);
                return Ok(false);
            }
            _ => {}
        }
        // zsh reads `{word` as `{ word`.
        let bare = self.bare();
        let glued = cmd.starts() && bare.len() > 1 && bare.starts_with('{');
        if glued && !bare.contains(['}', ',']) {
            self.open(cmd, out)?;
            cmd.push(lead, self.take(1).to_owned(), Kind::Lead);
            return Ok(false);
        }
        let from = self.at;
        let word = self.word()?;
        if self.at == from {
            // Nothing a word can start with: a byte no arm above takes.
            return Err(Unread);
        }
        if matches!(self.peek(), Some(b'<' | b'>'))
            && self.byte(self.at + 1) != Some(b'(')
            && is_prefix(&word)
        {
            let text = self.redirect(&word, cmd)?;
            cmd.push(lead, text, Kind::Redirect);
            return Ok(false);
        }
        if self.skips(&word, cmd)? {
            return Ok(false);
        }
        if !cmd.starts() {
            cmd.push(lead, program_name(word), Kind::Word);
            return Ok(false);
        }
        if is_opener(&word) {
            self.open(cmd, out)?;
        }
        match word.as_str() {
            "[[" => {
                let text = word + &self.test()?;
                cmd.push(lead, text, Kind::Closed);
            }
            "case" => {
                let head = self.case_head()?;
                cmd.push(lead, word + &head, Kind::Word);
                return Ok(true);
            }
            "function" => {
                let name = self.blanks().to_owned() + &self.word()?;
                cmd.push(lead, word + &name, Kind::Lead);
            }
            "repeat" => {
                let count = self.blanks().to_owned() + &self.word()?;
                cmd.push(lead, word + &count, Kind::Lead);
            }
            // The end of a block, and zsh's block behind it.
            "}" => cmd.push(lead, word, Kind::Closed),
            "always" if !cmd.is_empty() => cmd.push(lead, word, Kind::Closed),
            _ => {
                let kind = match assignment(&word) {
                    Kind::Word if LEADS.contains(&word.as_str()) || word.ends_with("()") => {
                        Kind::Lead
                    }
                    kind => kind,
                };
                cmd.push(lead, program_name(word), kind);
            }
        }
        Ok(false)
    }

    /// Whether `word`, just read, is no part of the command it stands in:
    /// `coproc` and zsh's dash, which a shell takes away before it looks for
    /// the program.
    ///
    /// What: behind a compound head either stays in front of a `cd`. The rules
    /// that follow a directory read none there, so they judge both directories.
    /// Test: `a_command_starts_behind_a_compound_head`,
    /// `the_dash_is_dropped_behind_other_modifiers`.
    fn skips(&mut self, word: &str, cmd: &Simple) -> Result<bool, Unread> {
        let start = cmd.starts() || cmd.opened();
        // It starts a command in the background, as `&` does.
        let coproc = start && word == "coproc";
        let blank = matches!(self.peek(), Some(b' ' | b'\t'));
        let dash = blank && unquoted(word) == "-" && (start || cmd.modified());
        if !coproc && !dash {
            return Ok(false);
        }
        if !cmd.is_leading() && self.next_word_is_cd() {
            return Ok(false);
        }
        if coproc && self.form == Form::Named {
            self.coproc_name()?;
        }
        Ok(true)
    }

    fn next_word_is_cd(&mut self) -> bool {
        let from = self.at;
        self.blanks();
        let next = unquoted(self.bare());
        self.at = from;
        next == "cd"
    }

    /// Step over a coprocess's name. A word is a name only in front of a
    /// compound command; bash takes any word.
    ///
    /// The blank behind the name stays ([`Self::parted`]): it parts the command
    /// from a word in front of `coproc`, whose own blank is gone with it.
    /// Test: `a_coprocess_name_is_read_with_any_blanks`,
    /// `a_coprocess_is_read_as_the_command_it_runs`.
    fn coproc_name(&mut self) -> Result<(), Unread> {
        let (from, docs, line) = (self.at, self.docs.len(), self.line);
        self.blanks();
        // `if (`, `while {`: a reserved word is no name.
        let named = !self.compound() && {
            let name = self.word()?;
            let gap = !self.blanks().is_empty();
            gap && !name.is_empty() && !name.ends_with("()") && self.compound()
        };
        self.parted = named;
        if !named {
            self.at = from;
            self.docs.truncate(docs);
            self.line = line;
        }
        Ok(())
    }

    /// Whether a compound command starts at the cursor.
    fn compound(&self) -> bool {
        let bare = self.bare();
        self.peek() == Some(b'(') || bare.starts_with('{') || is_opener(bare)
    }

    /// Before a compound command: end the redirections ahead of it as a command
    /// of their own, as they belong to the whole group.
    fn open(&mut self, cmd: &mut Simple, out: &mut String) -> Result<(), Unread> {
        if !cmd.redirected() {
            return Ok(());
        }
        if !self.docs.is_empty() {
            return Err(Unread);
        }
        cmd.end(out, " ; ");
        Ok(())
    }

    /// Read the `(` at the cursor, at the start of a word.
    fn paren(&mut self, cmd: &mut Simple) -> Result<(String, Kind), Unread> {
        if let Some(len) = empty_parens(self.rest()).filter(|_| !cmd.is_empty()) {
            // `name ()`: the body follows.
            cmd.restart();
            self.at += len;
            return Ok(("()".to_owned(), Kind::Lead));
        }
        // The words or the expression of a `for`: the body follows.
        let head = cmd.takes_a_list();
        let expression = (head || cmd.starts()) && self.is_arithmetic(self.at);
        if head || expression || !cmd.starts() {
            let kind = if head || cmd.starts() {
                Kind::Closed
            } else {
                Kind::Word
            };
            return Ok((self.group(head && !expression)?, kind));
        }
        self.at += 1;
        let inner = self.list(Some(b')'))?;
        self.at += 1;
        Ok((format!("({inner})"), Kind::Closed))
    }

    /// Read the word at the cursor, up to an unquoted blank or operator.
    fn word(&mut self) -> Result<String, Unread> {
        let mut word = String::new();
        while let Some(byte) = self.peek() {
            match byte {
                b'<' | b'>' | b'=' if self.byte(self.at + 1) == Some(b'(') => {
                    // `<( … )`, zsh's `=( … )` at the start of a word, or an
                    // array's `name=( … )`.
                    word.push_str(self.take(1));
                    if byte == b'=' && word.len() > 1 {
                        word.push_str(&self.group(true)?);
                        continue;
                    }
                    self.at += 1;
                    let inner = self.substitution()?;
                    word.push_str(&format!("({inner})"));
                }
                b'(' if !word.is_empty() => {
                    if let Some(len) = empty_parens(self.rest()) {
                        self.at += len;
                        word.push_str("()");
                        break;
                    }
                    word.push_str(&self.group(false)?);
                }
                b'\\' if self.byte(self.at + 1) == Some(b'\n') => self.at += 2,
                _ if ends_word(byte) => break,
                _ => self.token(&mut word, false)?,
            }
        }
        Ok(word)
    }

    /// Read ` WORD in` or ` WORD {` after `case`. Other text there is no
    /// command in either shell.
    fn case_head(&mut self) -> Result<String, Unread> {
        self.blanks();
        let subject = self.word()?;
        let waits = !self.docs.is_empty();
        let mut gap = String::new();
        self.space(&mut gap)?;
        if !(waits && gap.contains('\n')) {
            gap = " ".to_owned();
        }
        let word = self.bare();
        if subject.is_empty() || !matches!(word, "in" | "{") {
            return Err(Unread);
        }
        self.at += word.len();
        Ok(format!(" {subject}{gap}{word}"))
    }

    /// Read the commands of a `$(` or `<(` past its `)`.
    ///
    /// What: a here-document of the line around it waits for the newline of
    /// that line, not for one in here.
    /// Test: `a_waiting_body_is_taken_where_the_shell_takes_it`.
    fn substitution(&mut self) -> Result<String, Unread> {
        let (outer, line) = (std::mem::take(&mut self.docs), self.line);
        let inner = self.list(Some(b')'))?;
        self.at += 1;
        let left = std::mem::replace(&mut self.docs, outer);
        self.docs.extend(left);
        if !self.docs.is_empty() {
            self.line = line;
        }
        Ok(inner)
    }

    /// Copy blanks and newlines, and skip comments. A newline is followed by
    /// the here-document bodies that wait for it.
    fn space(&mut self, out: &mut String) -> Result<(), Unread> {
        loop {
            out.push_str(self.blanks());
            match self.peek() {
                Some(b'\n') if self.docs.is_empty() => out.push_str(self.take(1)),
                Some(b'\n') => self.newline(out)?,
                Some(b'#') => {
                    self.comment();
                }
                _ => return Ok(()),
            }
        }
    }

    /// Read the pattern of the next `case` arm, or the word that ends the
    /// `case`, which gives `true`.
    fn pattern(&mut self, out: &mut String) -> Result<bool, Unread> {
        self.space(out)?;
        let bare = self.bare();
        if matches!(bare, "esac" | "}") {
            out.push_str(self.take(bare.len()));
            return Ok(true);
        }
        if self.peek() == Some(b'(') {
            out.push_str(&self.group(false)?);
            return Ok(false);
        }
        loop {
            match self.peek() {
                None => return Err(Unread),
                Some(b')') => {
                    out.push_str(self.take(1));
                    return Ok(false);
                }
                Some(b'(') => out.push_str(&self.group(false)?),
                Some(b'\n') if !self.docs.is_empty() => self.newline(out)?,
                Some(_) => self.token(out, false)?,
            }
        }
    }
}

/// `word` without the `=` in front of it, zsh's spelling of a program's path.
/// Test: `every_sign_of_another_form_starts_the_scan`.
fn program_name(mut word: String) -> String {
    let named = word
        .strip_prefix('=')
        .and_then(|name| name.bytes().next())
        .is_some_and(|first| !b"=(){}".contains(&first));
    if named {
        word.remove(0);
    }
    word
}

#[cfg(test)]
#[path = "plain_form_tests.rs"]
mod tests;
