//! A quote map that opens a fresh quoting context in each `$( … )` and
//! backtick, as bash does (#13057).
//!
//! Why: [`QuoteScan::new`] does not nest. In `--body "$(cat <<'EOF'` it read
//! the `<<` and its delimiter as double-quoted text, so the here-document went
//! unframed and its prose reached the write readers as shell text; in
//! `"^## \[$(echo $v | cut -d'"' -f2)\]"` the inner `"` closed the outer one.
//! What: [`QuoteScan::nested_from`] builds the same per-byte map, except that
//! a `$(` or backtick outside single quotes pushes a context whose bytes carry
//! that substitution's own quote state, popped at the `)` that returns its
//! paren depth to zero or at the closing backtick. The [`Nest`] still open at
//! the end is returned, so a line-by-line reader can carry it to the next
//! line. `balanced` means no quote and no substitution is left open.
//! Test: `nested_quote_scan_opens_a_context_per_substitution_13057`.

use super::{Quote, QuoteScan};

/// One open substitution: the quote state around it, whether it is a
/// backtick, and its open `(` count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    outer: Quote,
    backtick: bool,
    depth: usize,
}

/// The quoting contexts open at the end of a scan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Nest {
    frames: Vec<Frame>,
    quote: Quote,
}

impl Default for Nest {
    fn default() -> Self {
        Self {
            frames: Vec::new(),
            quote: Quote::None,
        }
    }
}

impl Nest {
    /// Whether the innermost context is inside `'…'` or `"…"`.
    pub(in super::super) fn quoted(&self) -> bool {
        self.quote != Quote::None
    }

    /// Whether any open context sits inside `'…'` or `"…"`: the innermost,
    /// or one around an open substitution (`"$(`).
    pub(in super::super) fn inside_quotes(&self) -> bool {
        self.quoted() || self.frames.iter().any(|f| f.outer != Quote::None)
    }
}

impl QuoteScan {
    /// [`QuoteScan::nested_from`] from the top level, without the end state.
    pub(in super::super) fn nested(command: &str) -> Self {
        Self::nested_from(command, Nest::default()).0
    }

    /// The nesting quote map of `command`, starting in `nest`, and the
    /// contexts still open after its last byte.
    pub(in super::super) fn nested_from(command: &str, nest: Nest) -> (Self, Nest) {
        Self::scan_nested(command, nest, false)
    }

    /// The quote map the segment splitter reads: [`QuoteScan::nested`], with
    /// every byte of a substitution that sits inside `"…"` marked quoted, so
    /// `"$(a; b)"` still holds no separator; [`QuoteScan::new`] when that map
    /// does not balance.
    ///
    /// Why: [`QuoteScan::new`] closed the outer `"…"` at the first inner `"`
    /// of `"$(grep "it's" f)"`, so the apostrophe opened a `'…'` span and the
    /// splitter cut later commands inside their own quoted text.
    /// What: the plain map is built first, so the work budget is spent as
    /// before; the nesting map replaces it only when it balances and the
    /// command holds nothing that may misplace a substitution's closing `)`
    /// ([`may_misplace_a_close`]). In doubt the plain map stands, as it did
    /// before this map existed.
    /// Test: `split_shell_segments_read_quotes_inside_a_quoted_substitution`,
    /// `floor_d4_tests::a_push_after_a_paren_in_a_parameter_expansion_is_denied`.
    pub(in super::super) fn for_separators(command: &str) -> Self {
        let plain = Self::new(command);
        if may_misplace_a_close(command) {
            return plain;
        }
        let framed = Self::scan_nested(command, Nest::default(), true).0;
        if framed.balanced { framed } else { plain }
    }

    /// [`QuoteScan::nested_from`]; with `framed`, a byte inside a substitution
    /// that any open context quotes is recorded as [`Quote::Double`].
    fn scan_nested(command: &str, mut nest: Nest, framed: bool) -> (Self, Nest) {
        let bytes = command.as_bytes();
        let mut states = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let (c, quote) = (bytes[i], nest.quote);
            let shown = if framed && nest.inside_quotes() {
                Quote::Double
            } else {
                quote
            };
            states.push(shown);
            i += 1;
            match (quote, c) {
                (Quote::Single, b'\'') | (Quote::Double, b'"') => nest.quote = Quote::None,
                (Quote::Single, _) => {}
                (_, b'\\') if i < bytes.len() => {
                    states.push(shown);
                    i += 1;
                }
                (Quote::None, b'\'' | b'"') => {
                    let opened = if c == b'\'' {
                        Quote::Single
                    } else {
                        Quote::Double
                    };
                    *states.last_mut().expect("pushed") = opened;
                    nest.quote = opened;
                }
                // #13057: a `$(` or backtick outside single quotes starts a
                // fresh quoting context.
                (_, b'$') if bytes.get(i) == Some(&b'(') => {
                    states.push(shown);
                    i += 1;
                    nest.push(quote, false);
                }
                (_, b'`') if nest.frames.last().is_some_and(|f| f.backtick) => nest.pop(),
                (_, b'`') => nest.push(quote, true),
                (Quote::None, b'(' | b')') => match nest.frames.last_mut() {
                    Some(f) if !f.backtick && c == b'(' => f.depth += 1,
                    Some(f) if !f.backtick && f.depth > 0 => f.depth -= 1,
                    Some(f) if !f.backtick => nest.pop(),
                    _ => {}
                },
                _ => {}
            }
        }
        let balanced = nest.frames.is_empty() && nest.quote == Quote::None;
        (QuoteScan { states, balanced }, nest)
    }
}

/// Whether `command` holds text whose `(` or `)` the nesting map may count
/// wrongly: a `(` that opens no `$(` (subshell, arithmetic, extglob, a
/// `${v//(/}` pattern), a `${…}`, a `case` pattern's `)`, a `#` comment or a
/// here-document body.
fn may_misplace_a_close(command: &str) -> bool {
    let mut pairs = command.as_bytes().windows(2);
    let bare_open = command.starts_with('(') || pairs.any(|w| w[1] == b'(' && w[0] != b'$');
    bare_open || ["${", "esac", "#", "<<"].iter().any(|t| command.contains(t))
}

impl Nest {
    fn push(&mut self, outer: Quote, backtick: bool) {
        self.frames.push(Frame {
            outer,
            backtick,
            depth: 0,
        });
        self.quote = Quote::None;
    }

    fn pop(&mut self) {
        if let Some(frame) = self.frames.pop() {
            self.quote = frame.outer;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #13057: inside `"$( … )"` the bytes are code again, an inner quote
    /// pair does not close the outer string, and a line ending inside an open
    /// `$(` reports the substitution, not a quote, as open.
    #[test]
    fn nested_quote_scan_opens_a_context_per_substitution_13057() {
        let line = "gh x --body \"$(cat <<'EOF'";
        let (scan, nest) = QuoteScan::nested_from(line, Nest::default());
        assert!(scan.is_unquoted(line.find("<<").expect("op")));
        assert!(!scan.balanced && !nest.quoted());
        let (rest, end) = QuoteScan::nested_from(")\"", nest);
        assert!(rest.balanced && end == Nest::default());
        let cut = "s=\"^## \\[$(echo $v | cut -d'\"' -f2)\\]\" && echo \"$s\"";
        assert!(QuoteScan::nested(cut).balanced);
        assert!(!QuoteScan::new(cut).balanced);
        assert!(QuoteScan::nested(cut).is_unquoted(cut.find("&&").expect("and")));
        for open in ["echo \"$(x", "echo `x", "echo \"a", "echo $(echo 'a)"] {
            assert!(!QuoteScan::nested(open).balanced, "{open:?}");
        }
        assert!(!QuoteScan::nested("echo '$(x'").is_unquoted(7));
    }
}
