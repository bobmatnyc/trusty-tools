//! Quotes, expansions and nested text for [`super::plain_form`].
//!
//! Why / What: the scan's steps below the level of a word. A `$( … )` or a
//! backtick goes back to [`Scan::list`]; every other nested text is copied.
//! Test: `plain_form_tests.rs`.

use super::super::brace_text::quote_end;
use super::{Scan, Unread};

impl Scan<'_> {
    /// Read one quote, expansion or character. In `double` quotes a `'` and a
    /// `$'` are text.
    pub(super) fn token(&mut self, out: &mut String, double: bool) -> Result<(), Unread> {
        match self.peek() {
            Some(b'\\') => {
                out.push_str(self.take(1));
                out.push_str(self.char());
            }
            Some(b'\'') if !double => {
                let len = self.rest()[1..].find('\'').ok_or(Unread)?;
                out.push_str(self.take(len + 2));
            }
            Some(b'"') => {
                out.push_str(self.take(1));
                self.until(b'"', true, out)?;
            }
            Some(b'`') => self.backtick(out)?,
            Some(b'$') => self.dollar(out, double)?,
            _ => out.push_str(self.char()),
        }
        Ok(())
    }

    /// Read tokens up to and including the byte `close`.
    pub(super) fn until(
        &mut self,
        close: u8,
        double: bool,
        out: &mut String,
    ) -> Result<(), Unread> {
        loop {
            match self.peek() {
                None => return Err(Unread),
                Some(byte) if byte == close => {
                    out.push_str(self.take(1));
                    return Ok(());
                }
                Some(_) => self.token(out, double)?,
            }
        }
    }

    /// Read the `$` at the cursor and what it expands.
    fn dollar(&mut self, out: &mut String, double: bool) -> Result<(), Unread> {
        self.deeper()?;
        let rest = self.rest();
        if rest.starts_with("$((") && self.is_arithmetic(self.at + 1) {
            out.push_str(self.take(1));
            out.push_str(&self.group(false)?);
        } else if rest.starts_with("$(") {
            self.at += 2;
            let inner = self.substitution()?;
            // Never spell a `$((` the source did not have.
            let gap = if inner.starts_with('(') && !rest.starts_with("$((") {
                " "
            } else {
                ""
            };
            out.push_str(&format!("$({gap}{inner})"));
        } else if rest.starts_with("${") {
            out.push_str(self.take(2));
            self.until(b'}', double, out)?;
        } else if rest.starts_with("$'") && !double {
            out.push_str(self.take(2));
            loop {
                match self.peek() {
                    None => return Err(Unread),
                    Some(b'\'') => break out.push_str(self.take(1)),
                    Some(b'\\') => {
                        out.push_str(self.take(1));
                        out.push_str(self.char());
                    }
                    Some(_) => out.push_str(self.char()),
                }
            }
        } else {
            // `$#` and `$$` are parameters.
            let len = if rest.starts_with("$#") || rest.starts_with("$$") {
                2
            } else {
                1
            };
            out.push_str(self.take(len));
        }
        self.depth -= 1;
        Ok(())
    }

    /// Read a backtick substitution. A changed one is written as `$( … )`.
    fn backtick(&mut self, out: &mut String) -> Result<(), Unread> {
        self.deeper()?;
        let from = self.at + 1;
        let mut end = from;
        while self.byte(end).ok_or(Unread)? != b'`' {
            end += if self.byte(end) == Some(b'\\') { 2 } else { 1 };
        }
        let raw = self.text.get(from..end).ok_or(Unread)?;
        let mut code = String::with_capacity(raw.len());
        let mut chars = raw.chars().peekable();
        while let Some(c) = chars.next() {
            let escapes = c == '\\' && chars.peek().is_some_and(|n| matches!(n, '`' | '\\' | '$'));
            code.push(if escapes {
                chars.next().unwrap_or(c)
            } else {
                c
            });
        }
        // Each level reads the text of the one around it once more.
        crate::commands::pm_guard_work_budget::spend(code.len());
        let inner = Scan::read(&code, self.form, self.depth)?;
        if inner == code {
            out.push_str(&self.text[self.at..=end]);
        } else {
            out.push_str(&format!("$( {inner})"));
        }
        self.at = end + 1;
        self.depth -= 1;
        Ok(())
    }

    /// Read the `( … )` at the cursor as text: a pattern, an arithmetic
    /// expression or, with `array`, a word list, which may hold comments.
    pub(super) fn group(&mut self, array: bool) -> Result<String, Unread> {
        self.deeper()?;
        let mut out = self.take(1).to_owned();
        loop {
            match self.peek() {
                None => return Err(Unread),
                Some(b')') => break out.push_str(self.take(1)),
                Some(b'(') => out.push_str(&self.group(array)?),
                // The shells differ in where the waiting body starts.
                Some(b'\n') if !self.docs.is_empty() => return Err(Unread),
                Some(b'#') if array && out.ends_with([' ', '\t', '\n', '(']) => {
                    self.comment();
                }
                Some(_) => self.token(&mut out, false)?,
            }
        }
        self.depth -= 1;
        Ok(out)
    }

    /// Whether the `((` at `from` closes with `))`, as an expression does.
    pub(super) fn is_arithmetic(&self, from: usize) -> bool {
        if self.byte(from + 1) != Some(b'(') {
            return false;
        }
        let (mut depth, mut at) = (0usize, from);
        while let Some(byte) = self.byte(at) {
            match byte {
                b'\\' => at += 1,
                b'\'' | b'"' => at = quote_end(self.text.as_bytes(), at) - 1,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 1 {
                        crate::commands::pm_guard_work_budget::spend(at - from);
                        return self.byte(at + 1) == Some(b')');
                    }
                }
                _ => {}
            }
            at += 1;
        }
        crate::commands::pm_guard_work_budget::spend(self.text.len() - from);
        false
    }

    /// Read the rest of a `[[ … ]]` test.
    pub(super) fn test(&mut self) -> Result<String, Unread> {
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(Unread),
                Some(b']') if out.ends_with([' ', '\t', '\n']) && self.bare().starts_with("]]") => {
                    out.push_str(self.take(2));
                    return Ok(out);
                }
                Some(b'\n') if !self.docs.is_empty() => self.newline(&mut out)?,
                Some(_) => self.token(&mut out, false)?,
            }
        }
    }
}
