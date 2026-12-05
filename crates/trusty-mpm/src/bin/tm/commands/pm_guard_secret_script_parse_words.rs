//! How the parse adapter spells one word for the candidate reader (#10567),
//! split from `pm_guard_secret_script_parse.rs` for the 500-SLOC cap.
//!
//! Why: the walk's candidate reader expects words as the lexer spelled them.
//! What: [`push_word`] and [`render`]; an expansion stays as written, so a
//! computed word is visible as computed.
//! Test: `pm_guard_secret_script_parse_tests.rs`, `pm_guard_secret_fp_10567_tests.rs`.

use tree_sitter::Node;

use super::bindings::{Env, bound, follows_use};
use super::{named, text};

/// Push the argv words of one child of a command or statement: a word as
/// `(spelling, literal value)`, a redirect as its operator then its target.
/// #10567 phase 2: `env` holds the same-line literals a `"…"` string's
/// `$NAME` resolves to (`bindings::in_effect`); `None` resolves nothing.
pub(super) fn push_word(
    node: Node,
    src: &str,
    env: Option<&Env>,
    out: &mut Vec<(String, Option<String>)>,
) {
    match node.kind() {
        "file_redirect" | "herestring_redirect" => {
            let target = node.child_by_field_name("destination").or_else(|| {
                named(node)
                    .into_iter()
                    .rfind(|c| c.kind() != "file_descriptor")
            });
            let op_end = target.map_or(node.end_byte(), |t| t.start_byte());
            let op = src.get(node.start_byte()..op_end).unwrap_or("").trim();
            out.push((op.to_string(), None));
            if let Some(target) = target {
                out.push(render_in(target, src, env));
                // #10567: `cmd < in a b` — words after the target are arguments.
                for extra in named(node)
                    .into_iter()
                    .filter(|c| c.start_byte() > target.start_byte())
                {
                    out.push(render_in(extra, src, env));
                }
            }
        }
        "heredoc_redirect" => {
            // The candidate reader skips `<<` and the delimiter word after it.
            out.push(("<<".to_string(), None));
            let start = named(node)
                .into_iter()
                .find(|c| c.kind() == "heredoc_start");
            out.push((start.map_or("", |s| text(s, src)).to_string(), None));
            for child in named(node) {
                if !matches!(
                    child.kind(),
                    "heredoc_start" | "heredoc_body" | "heredoc_end" | "pipeline"
                ) && node.child_by_field_name("right") != Some(child)
                {
                    push_word(child, src, env, out);
                }
            }
        }
        _ => out.push(render_in(node, src, env)),
    }
}

/// One word's spelling for the candidate reader, and its value when literal.
///
/// What: quotes removed and backslashes resolved; a parameter expansion,
/// ANSI-C string or brace expression kept as written (it carries `$` or `{`,
/// so the reader sees a computed word); a substitution as `$(…)`, `` `…` ``,
/// `<(…)` or `>(…)`.
pub(super) fn render(node: Node, src: &str) -> (String, Option<String>) {
    render_in(node, src, None)
}

/// [`render`], with a `"…"` string's bound `$NAME` read as its literal (#10567).
fn render_in(node: Node, src: &str, env: Option<&Env>) -> (String, Option<String>) {
    let raw = text(node, src);
    match node.kind() {
        "word" | "number" => {
            let plain = unescape(raw);
            (plain.clone(), Some(plain))
        }
        "raw_string" => {
            let inner = raw
                .trim_start_matches('\'')
                .trim_end_matches('\'')
                .to_string();
            (inner.clone(), Some(inner))
        }
        "command_name" => named(node)
            .first()
            .map_or((raw.to_string(), None), |c| render_in(*c, src, env)),
        "string" => parts(node, src, true, env),
        "concatenation" => parts(node, src, false, env),
        "command_substitution" if raw.starts_with('`') => ("`…`".to_string(), None),
        "command_substitution" => ("$(…)".to_string(), None),
        "process_substitution" => (format!("{}…)", raw.get(..2).unwrap_or("<(")), None),
        "variable_assignment" => {
            let value = node.child_by_field_name("value");
            let head_end = value.map_or(node.end_byte(), |v| v.start_byte());
            let head = src.get(node.start_byte()..head_end).unwrap_or("");
            let (value, literal) =
                value.map_or((String::new(), Some(String::new())), |v| render(v, src));
            (
                format!("{head}{value}"),
                literal.map(|l| format!("{head}{l}")),
            )
        }
        _ => (raw.to_string(), None),
    }
}

/// A `"…"` string or a concatenation, part by part. #10567 phase 2: only an
/// expansion inside the quotes resolves; an unquoted one may split or glob.
fn parts(node: Node, src: &str, quoted: bool, env: Option<&Env>) -> (String, Option<String>) {
    let mut spelled = String::new();
    let mut literal = Some(String::new());
    let mut at = node.start_byte() + usize::from(quoted);
    let end = node.end_byte().saturating_sub(usize::from(quoted)).max(at);
    for child in named(node) {
        if quoted && child.start_byte() > at {
            let gap = src.get(at..child.start_byte()).unwrap_or("");
            spelled.push_str(gap);
            if let Some(l) = literal.as_mut() {
                l.push_str(gap);
            }
        }
        at = child.end_byte();
        // #10567: an unbraced `$NAME` resolves only where bash and zsh agree
        // it ends (zsh reads `"$S[1]"` as a subscript, `"$S:h"` as a modifier).
        let ends = child.kind() != "simple_expansion"
            || child.end_byte() >= end
            || follows_use(src.get(child.end_byte()..).and_then(|t| t.chars().next()));
        let resolved = env
            .filter(|_| quoted && ends)
            .and_then(|e| bound(child, src, e));
        let (s, l) = if quoted && child.kind() == "string_content" {
            let content = text(child, src).to_string();
            (content.clone(), Some(content))
        } else if let Some(value) = resolved {
            (value.clone(), Some(value.clone()))
        } else {
            render_in(child, src, env)
        };
        spelled.push_str(&s);
        literal = literal.zip(l).map(|(mut a, b)| {
            a.push_str(&b);
            a
        });
    }
    if quoted && end > at {
        let tail = src.get(at..end).unwrap_or("");
        spelled.push_str(tail);
        if let Some(l) = literal.as_mut() {
            l.push_str(tail);
        }
    }
    (spelled, literal)
}

/// `raw` with each backslash escape resolved, as the shell removes quotes.
fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
        } else if let Some(n) = chars.next().filter(|n| *n != '\n') {
            out.push(n);
        }
    }
    out
}
