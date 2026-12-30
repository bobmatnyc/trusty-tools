//! Redirections and here-document bodies for [`super::plain_form`].
//!
//! Why / What: the scan's steps from a redirection's operator to its target,
//! and from a newline over the bodies that wait for it.
//! Test: `plain_form_tests.rs`.

use super::super::bash_tokens::is_redirect_prefix;
use super::super::heredoc::{delimiter_word, is_terminator};
use super::super::heredoc_line::line_runs_a_shell;
use super::super::plain_words::{Simple, hands_body_to_shell};
use super::{Scan, Unread, ends_word};

/// Redirection operators but `<<` and `<<-`, longest first.
const REDIRECTS: &[&str] = &[
    ">>&|", ">>&!", ">>&", "&>>|", "&>>!", "&>>", "&>|", "&>!", "&>", ">>|", ">>!", ">>", ">&|",
    ">&!", ">&", "<>", ">|", ">!", ">", "<<<", "<&", "<",
];

/// A here-document whose body has not started yet.
pub(super) struct Doc {
    pub(super) word: String,
    pub(super) quoted: bool,
    pub(super) tabs: bool,
}

impl Scan<'_> {
    /// Read a redirection with `prefix` in front of its operator.
    pub(super) fn redirect(&mut self, prefix: &str, cmd: &Simple) -> Result<String, Unread> {
        let rest = self.rest();
        if rest.starts_with("<<") && !rest.starts_with("<<<") {
            let from = self.at;
            self.at += 2;
            let tabs = self.peek() == Some(b'-');
            self.at += usize::from(tabs);
            self.blanks();
            let end = self
                .rest()
                .find('\n')
                .map_or(self.text.len(), |n| self.at + n);
            let line = &self.text.as_bytes()[..end];
            let (word, quoted, after) = delimiter_word(line, self.at).ok_or(Unread)?;
            if after == self.at {
                return Err(Unread);
            }
            self.at = after;
            self.docs.push(Doc { word, quoted, tabs });
            return Ok(format!("{prefix}{}", &self.text[from..after]));
        }
        let op = REDIRECTS
            .iter()
            .find(|op| rest.starts_with(**op))
            .ok_or(Unread)?;
        self.at += op.len();
        let gap = if self.blanks().is_empty() { "" } else { " " };
        let target = self.word()?;
        // bash reads the `!` of `>! a b` as the file, zsh reads `a` as it. bash
        // has no `>>&`.
        let clobbers = op.ends_with('!') && *op != ">>&!";
        if clobbers && !gap.is_empty() && (cmd.starts() || cmd.opened()) {
            let after = self.rest().trim_start_matches([' ', '\t']);
            if after.bytes().next().is_some_and(|b| !ends_word(b)) {
                return Err(Unread);
            }
        }
        Ok(format!("{prefix}{op}{gap}{target}"))
    }

    /// Read the newline at the cursor and the here-document bodies after it.
    pub(super) fn newline(&mut self, out: &mut String) -> Result<(), Unread> {
        let operator_line = &self.text[self.line..self.at];
        out.push_str(self.take(1));
        let docs = std::mem::take(&mut self.docs);
        let runs = !docs.is_empty() && line_runs_a_shell(operator_line);
        // Prose handed to `git commit -m "$(cat <<'EOF'` is no shell text.
        let must_read = runs && hands_body_to_shell(operator_line);
        for doc in docs {
            let (from, len) = (self.at, self.text.len());
            // A body with no end line runs to the end of the text.
            let (mut end, mut next, mut line) = (len, len, from);
            while line < len {
                let stop = self.text[line..].find('\n').map_or(len, |n| line + n);
                if is_terminator(&self.text[line..stop], &doc.word, doc.tabs, stop == len) {
                    (end, next) = (line, stop);
                    break;
                }
                line = stop + 1;
            }
            let body = &self.text[from..end];
            let plain = runs.then(|| Scan::read(body, self.form, self.depth));
            match plain {
                Some(Ok(plain)) => out.push_str(&plain),
                Some(Err(unread)) if must_read => return Err(unread),
                _ if doc.quoted => out.push_str(body),
                _ => self.expanded(body, out)?,
            }
            self.at = next;
            out.push_str(&self.text[end..next]);
            out.push_str(self.take(1));
        }
        self.line = self.at;
        Ok(())
    }

    /// Copy a body the shell expands: only its substitutions are commands.
    fn expanded(&self, body: &str, out: &mut String) -> Result<(), Unread> {
        let mut scan = Scan {
            text: body,
            at: 0,
            form: self.form,
            depth: self.depth,
            docs: Vec::new(),
            line: 0,
            parted: false,
        };
        while let Some(byte) = scan.peek() {
            if byte == b'"' {
                out.push_str(scan.take(1));
            } else {
                scan.token(out, true)?;
            }
        }
        Ok(())
    }
}

/// Whether `word` belongs to the redirection behind it: `2`, `{fd}`, `{fd[0]}`.
pub(super) fn is_prefix(word: &str) -> bool {
    let indexed = word
        .strip_prefix('{')
        .and_then(|w| w.strip_suffix("]}"))
        .and_then(|w| w.split_once('['));
    is_redirect_prefix(word)
        || indexed.is_some_and(|(name, _)| is_redirect_prefix(&format!("{{{name}}}")))
}
