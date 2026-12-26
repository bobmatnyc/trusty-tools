//! The words of one simple command, for [`super::plain_form`].
//!
//! Why / What: [`Simple`] collects a command's words and redirections in source
//! order and writes them with the redirections last, but only when a word
//! follows one. A command that is in order already is written as it was read.
//! Test: `plain_form_tests.rs`.

use super::shell_lex::DASH_C_SHELLS;

/// What one [`Piece`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// The program or an argument: no command starts behind it.
    Word,
    /// A test, an expression, a group, a `for` word list or the end of a block:
    /// zsh starts a body behind it.
    Closed,
    /// A reserved word, `name()` or `NAME=value`: a command may start behind it.
    Lead,
    /// An assignment the rules do not know as one: `a+=1`, `a[0]=1`, `a=(1)`.
    Assign,
    /// A redirection with its target.
    Redirect,
}

/// Programs beside [`DASH_C_SHELLS`] that read shell text.
const MORE_SHELLS: &[&str] = &[
    "eval", "source", "fish", "csh", "tcsh", "mksh", "yash", "rbash", "sudo",
];

struct Piece {
    /// The blanks in front of it.
    lead: String,
    text: String,
    kind: Kind,
}

/// One simple command while it is read.
#[derive(Default)]
pub(super) struct Simple {
    pieces: Vec<Piece>,
    /// Its program is read.
    placed: bool,
    /// The word before is a `{` that may be an argument or may open a body.
    opened: bool,
    /// The words so far are the head of a `for`, whose list may follow.
    list: bool,
    /// The zsh modifier the words so far belong to.
    modifier: Modifier,
}

/// What the words of a command in front of its program are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Modifier {
    #[default]
    None,
    /// `noglob`, `nocorrect` or `builtin`.
    Plain,
    /// `exec`, which takes options.
    Exec,
    /// An option of `exec` whose value follows.
    Value,
}

impl Modifier {
    /// The state behind one more word, its quotes dropped.
    fn then(self, word: &str) -> Self {
        match word {
            "noglob" | "nocorrect" | "builtin" if self != Self::Value => Self::Plain,
            "exec" if self != Self::Value => Self::Exec,
            _ if self == Self::Value => Self::Exec,
            _ if self == Self::Exec && word.len() > 1 && word.starts_with('-') => {
                if word.ends_with('a') {
                    Self::Value
                } else {
                    Self::Exec
                }
            }
            _ => Self::None,
        }
    }
}

impl Simple {
    pub(super) fn push(&mut self, lead: &str, text: String, kind: Kind) {
        self.track(&text, kind);
        self.pieces.push(Piece {
            lead: lead.to_owned(),
            text,
            kind,
        });
    }

    /// Keep where in the command the next word stands. A redirection may stand
    /// anywhere and changes nothing.
    fn track(&mut self, text: &str, kind: Kind) {
        if kind == Kind::Redirect {
            return;
        }
        let first = !self.placed;
        self.opened = kind == Kind::Word && text == "{";
        if kind != Kind::Word {
            // A `Closed` ends the head it stands in.
            self.placed = false;
            self.list = false;
            self.modifier = Modifier::None;
            return;
        }
        self.placed = true;
        if first {
            self.list = matches!(text, "for" | "foreach" | "select");
        } else if text == "in" {
            self.list = false;
        }
        self.modifier = if !first && self.modifier == Modifier::None {
            Modifier::None
        } else {
            self.modifier.then(&unquoted(text))
        };
    }

    /// Whether the word before is a `{` that zsh may start a body with.
    pub(super) fn opened(&self) -> bool {
        self.opened
    }

    /// Whether only zsh's modifiers were read, so its dash may follow.
    pub(super) fn modified(&self) -> bool {
        matches!(self.modifier, Modifier::Plain | Modifier::Exec)
    }

    /// Whether a `( … )` here is the word list of a `for`.
    pub(super) fn takes_a_list(&self) -> bool {
        self.list
    }

    /// Whether nothing but reserved words, assignments and redirections was
    /// read, and no body was started in another way.
    pub(super) fn is_leading(&self) -> bool {
        let head =
            |p: &Piece| matches!(p.kind, Kind::Word | Kind::Closed) || p.text.starts_with("repeat");
        !self.pieces.iter().any(head)
    }

    /// Whether the next word is a program or a reserved word.
    pub(super) fn starts(&self) -> bool {
        !self.placed
    }

    /// The word before was a function's name: its body starts next.
    pub(super) fn restart(&mut self) {
        self.placed = false;
    }

    pub(super) fn is_empty(&self) -> bool {
        self.pieces.is_empty()
    }

    pub(super) fn redirected(&self) -> bool {
        self.pieces.iter().any(|p| p.kind == Kind::Redirect)
    }

    /// Write the command and `trail` behind it, and start a new one.
    ///
    /// What: an assignment of [`Kind::Assign`] in front of a program becomes a
    /// command of its own, as no rule reads past it.
    pub(super) fn end(&mut self, out: &mut String, trail: &str) {
        let pieces = std::mem::take(self).pieces;
        let mut redirected = false;
        let late_word = pieces.iter().any(|piece| {
            redirected |= piece.kind == Kind::Redirect;
            redirected && piece.kind != Kind::Redirect
        });
        let splits = pieces
            .iter()
            .any(|p| matches!(p.kind, Kind::Word | Kind::Closed))
            && pieces.iter().any(|p| p.kind == Kind::Assign);
        if !late_word && !splits {
            for piece in &pieces {
                out.push_str(&piece.lead);
                out.push_str(&piece.text);
            }
            out.push_str(trail);
            return;
        }
        let (moved, words): (Vec<_>, Vec<_>) =
            pieces.iter().partition(|p| p.kind == Kind::Redirect);
        for piece in words.into_iter().chain(moved) {
            // `\r` and a continuation are blanks too.
            out.push(' ');
            out.push_str(&piece.text);
            if splits && piece.kind == Kind::Assign {
                out.push_str(" ;");
            }
        }
        out.push_str(trail);
    }
}

/// Whether `word` starts a compound command that a redirection cannot be moved
/// behind by one step, as separators stand inside it.
pub(super) fn is_opener(word: &str) -> bool {
    matches!(
        word,
        "{" | "if" | "while" | "until" | "for" | "foreach" | "select" | "case" | "repeat" | "[["
    )
}

/// The kind of `word` where a command may start.
pub(super) fn assignment(word: &str) -> Kind {
    let name = word
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
        .count();
    if name == 0 || word.as_bytes()[0].is_ascii_digit() {
        return Kind::Word;
    }
    let rest = &word[name..];
    if let Some(value) = rest.strip_prefix('=') {
        return if value.starts_with('(') {
            Kind::Assign
        } else {
            Kind::Lead
        };
    }
    let element = rest.starts_with('[') && (rest.contains("]=") || rest.contains("]+="));
    if rest.starts_with("+=") || element {
        Kind::Assign
    } else {
        Kind::Word
    }
}

/// `text` as a shell reads its words: continuations joined, then without the
/// quoting bytes.
pub(super) fn unquoted(text: &str) -> String {
    strip_quotes(&text.replace("\\\n", ""))
}

fn strip_quotes(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect()
}

/// Whether `text`, or a string in it, may have another plain form than itself.
///
/// Why: a sign that one step looks for and another does not lets a spelling
/// past the second, so all of them ask here: [`super::plain_form`] itself, and
/// [`super::plain_reading`] for the strings a shell runs.
/// What: reads the text without its quotes, and with and without its
/// continuations joined, as a `\` in front of one may be quoted itself. It
/// answers `true` for much that has one form only, which costs a scan.
/// Test: `every_sign_of_another_form_starts_the_scan`.
pub(super) fn has_sign(text: &str) -> bool {
    const SIGNS: &[&str] = &["<", ">", "#", "coproc", "+=", "]=", "=(", "- ", "-\t"];
    let spaced = |text: &str| {
        text.match_indices('(')
            .any(|(at, _)| empty_parens(&text[at..]).is_some_and(|len| len > 2))
    };
    let signs =
        |bare: &str| SIGNS.iter().any(|s| bare.contains(s)) || spaced(bare) || has_equals(bare);
    spaced(text) || signs(&unquoted(text)) || signs(&strip_quotes(text))
}

/// Whether a word of `text` starts with a `=` in front of a name.
fn has_equals(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().any(|(at, byte)| {
        let starts = at == 0 || b" \t\r\n;&|(){}`".contains(&bytes[at - 1]);
        let names = |next: &u8| !b" \t\r\n;&|<>(){}=".contains(next);
        *byte == b'=' && starts && bytes.get(at + 1).is_some_and(names)
    })
}

/// The length of the empty parameter list `text` starts with: `(` and `)`
/// with nothing but blanks and `\`-newlines between them.
/// Test: `an_empty_parameter_list_is_read_with_any_blanks`.
pub(super) fn empty_parens(text: &str) -> Option<usize> {
    let mut rest = text.strip_prefix('(')?;
    loop {
        rest = rest.trim_start_matches([' ', '\t']);
        match rest.strip_prefix("\\\n") {
            Some(after) => rest = after,
            None => break,
        }
    }
    let after = rest.strip_prefix(')')?;
    Some(text.len() - after.len())
}

/// Whether a here-document on `line` goes to a shell as its text: a shell is
/// named in the command that opens it, in one around its substitution, or
/// behind a `|` or `>(` after it.
///
/// Why: `heredoc_line::line_runs_a_shell` also takes a computed program for a
/// shell, `git commit -m "$(cat <<'EOF'` included, whose body is prose.
/// Test: `a_commit_message_is_not_shell_text`.
pub(super) fn hands_body_to_shell(line: &str) -> bool {
    let names = |text: &str| {
        text.split(|c: char| c.is_whitespace() || "'\"`()<>;&|".contains(c))
            .filter(|word| !word.is_empty())
            .enumerate()
            .any(|(at, word)| {
                let base = word.rsplit('/').next().unwrap_or(word);
                let bare = base.trim_end_matches(|c: char| c.is_ascii_digit() || ".-".contains(c));
                // A computed program may be a shell.
                (at == 0 && word.len() > 1 && word.starts_with('$'))
                    || DASH_C_SHELLS.contains(&bare)
                    || base == "."
                    || MORE_SHELLS.contains(&bare)
            })
    };
    line.match_indices("<<").any(|(at, _)| {
        crate::commands::pm_guard_work_budget::spend(line.len());
        let mut after = line[at..].split(['|', '(']).skip(1);
        let mut before = &line[..at];
        after.any(names)
            || loop {
                let start = before.rfind([';', '&', '|', '(', '`', '{']);
                if names(&before[start.map_or(0, |i| i + 1)..]) {
                    break true;
                }
                match before.rfind("$(").max(before.rfind('`')) {
                    Some(open) => before = &before[..open],
                    None => break false,
                }
            }
    })
}
