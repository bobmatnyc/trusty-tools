//! The value of one shell word, read from its syntax node (#11431).
//!
//! Test: `facts_tests.rs` (`quoting_wrappers_cd_and_shell_literals`).

use std::path::Path;

use tree_sitter::Node;

use super::facts::Word;

/// The source text of `node`.
pub(super) fn text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

/// The named children of `node`, in text order.
pub(super) fn named_children(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).collect()
}

/// Evaluate one word node; the flag says a substitution was inside it.
pub(super) fn eval_word(node: Node, src: &[u8], home: &Path) -> (Word, bool) {
    match node.kind() {
        "command_name" => named_children(node)
            .first()
            .map_or((Word::Dynamic, false), |c| eval_word(*c, src, home)),
        "word" | "number" => (
            Word::Lit(expand_tilde(&unescape(text(node, src)), home)),
            false,
        ),
        "raw_string" => (
            Word::Lit(text(node, src).trim_matches('\'').to_owned()),
            false,
        ),
        "string" => eval_parts(node, src, home, true),
        "concatenation" => eval_parts(node, src, home, false),
        "simple_expansion" | "expansion" => (home_var(text(node, src), home), false),
        "command_substitution" | "process_substitution" => (Word::Dynamic, true),
        _ => (Word::Dynamic, false),
    }
}

/// A `"..."` string or a concatenation: literal only when every part is.
fn eval_parts(node: Node, src: &[u8], home: &Path, quoted: bool) -> (Word, bool) {
    let mut out = String::new();
    let mut dynamic = false;
    let mut subst = false;
    let mut pos = node.start_byte() + usize::from(quoted);
    let end = node.end_byte() - usize::from(quoted);
    for child in named_children(node) {
        // Unnamed bytes between parts (`"a $X b"` spacing) are literal text.
        if quoted && child.start_byte() > pos {
            out.push_str(std::str::from_utf8(&src[pos..child.start_byte()]).unwrap_or(""));
        }
        pos = child.end_byte();
        let (word, s) = if quoted && child.kind() == "string_content" {
            (Word::Lit(text(child, src).to_owned()), false)
        } else {
            eval_word(child, src, home)
        };
        subst |= s;
        match word {
            Word::Lit(s) => out.push_str(&s),
            Word::Dynamic => dynamic = true,
        }
    }
    if quoted && end > pos {
        out.push_str(std::str::from_utf8(&src[pos..end]).unwrap_or(""));
    }
    if dynamic {
        (Word::Dynamic, subst)
    } else {
        (Word::Lit(out), subst)
    }
}

fn home_var(raw: &str, home: &Path) -> Word {
    if raw == "$HOME" || raw == "${HOME}" {
        Word::Lit(home.display().to_string())
    } else {
        Word::Dynamic
    }
}

/// `raw` without its backslash quoting.
pub(super) fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(n);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// `word` with a leading `~` as `home`.
pub(super) fn expand_tilde(word: &str, home: &Path) -> String {
    if word == "~" {
        home.display().to_string()
    } else if let Some(rest) = word.strip_prefix("~/") {
        home.join(rest).display().to_string()
    } else {
        word.to_owned()
    }
}
