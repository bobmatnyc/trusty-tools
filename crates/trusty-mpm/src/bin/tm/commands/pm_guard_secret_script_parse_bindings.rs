//! Which variables a command line provably set to a literal before a
//! command (#10567, phase 2), split from `pm_guard_secret_script_parse.rs`
//! for the 500-SLOC cap.
//!
//! Why: agents run `S=/opt/tools; sh -c "$S/gate-log …"`. The outer shell
//! expands `"$S"` before `sh` runs, so the string runs `/opt/tools/gate-log`,
//! but the parse refused it as a computed command word. When the value bash
//! uses is provably the literal, the string can be judged as written out.
//! What: [`in_effect`] answers the bindings provable at one command, and
//! [`bound`] the literal for one `$NAME` or `${NAME}`. Anything it cannot
//! prove leaves the name out, so the parse still refuses it.
//! Test: `pm_guard_secret_script_bindings_tests.rs`.

use std::collections::HashMap;

use tree_sitter::Node;

use super::words::render;
use super::{Ctx, MAX_TREE_DEPTH, named, text};

/// Variable name to the literal value bash will expand it to.
pub(super) type Env = HashMap<String, String>;

/// Shell-managed variables: the shell may give them another value.
const MANAGED: &str = "RANDOM SRANDOM SECONDS LINENO EPOCHSECONDS EPOCHREALTIME PWD OLDPWD \
    CDPATH DIRSTACK PPID UID EUID GID EGID GROUPS HISTCMD FUNCNAME OPTIND OPTARG REPLY IFS \
    PATH FPATH MANPATH MODULE_PATH COLUMNS LINES ARGC TTYIDLE ERRNO USERNAME HOST SHLVL";

/// One statement run before the command, in order.
enum Step<'t> {
    Statement(Node<'t>),
    /// A statement whose effect is unknown: an `||` chain, a backgrounded one.
    Opaque,
}

/// The variables provably bound to a literal when `command` expands its words.
///
/// Why: see the module doc. What: every statement run before `command` in
/// the same list — joined by `;`, a newline or `&&`, never `||`, `|` or `&`,
/// and never inside a subshell, group or compound — must be a plain
/// assignment of a literal ([`literal_assignments`]). #10567 (code-critic
/// round 1): any other statement, before or after the binding, may be a
/// function from the shell snapshot that changes the name or gives it an
/// attribute (`typeset -gu`), so it proves nothing. `command` itself must
/// carry no prefix assignment and no word that assigns. A text that is
/// computed, nested in another script or runs `alias` proves nothing. Fails
/// closed: an empty map leaves every expansion as written.
/// Test: `a_same_line_literal_command_word_resolves_10567`,
/// `a_binding_that_is_not_provable_still_refuses_10567`,
/// `a_value_the_shell_may_change_still_refuses_10567`.
pub(super) fn in_effect(command: Node, ctx: &Ctx) -> Env {
    let mut env = Env::new();
    // #10567: a computed text is spelled, not run as written; an alias may
    // turn any word into an assignment; a nested script may call a function
    // its parent defined, which this text cannot see.
    if ctx.computed || ctx.aliased || ctx.nesting > 0 || !plain_command(command, ctx.src) {
        return env;
    }
    let Some(steps) = steps_before(command) else {
        return env;
    };
    for step in steps {
        let applied = match step {
            Step::Statement(node) if node.kind() == "comment" => true,
            Step::Statement(node) => literal_assignments(node, ctx.src, &mut env),
            Step::Opaque => false,
        };
        if !applied {
            return Env::new();
        }
    }
    env
}

/// Whether the words before the carrier string are plain literals, so no
/// expansion runs before the outer shell expands the carrier.
///
/// Why: #10567 (code-critic round 1) — zsh expands words left to right, and
/// `env X=$a[S=1] sh -c "$S/x"` sets `S` before `"$S/x"` expands. What: the
/// first word that is not a literal must be the carrier (`script`, or an
/// option ending in it); every word before it is a literal of
/// [`safe_value`] characters or `=`.
/// Test: `a_value_the_shell_may_change_still_refuses_10567`.
pub(super) fn literal_prefix(words: &[(String, Option<String>)], script: &str) -> bool {
    let Some(at) = words.iter().position(|(_, literal)| literal.is_none()) else {
        return false;
    };
    let carrier = &words[at].0;
    let is_carrier = script.starts_with(carrier.as_str())
        || (carrier.starts_with('-') && carrier.ends_with(script));
    is_carrier
        && words[..at]
            .iter()
            .all(|(spelled, _)| safe_value(&spelled.replace('=', "")))
}

/// Whether the command word of a computed `-c`/`eval` `script` is one
/// same-line use and nothing else.
///
/// Why: #10567 (code-critic round 1) — only a use whose expansion bash and
/// zsh agree on may resolve. What: `script` starts with `${NAME}`, or with
/// `$NAME` followed by its end, `/` or whitespace (zsh reads `$S[1]` as a
/// subscript and `$S:h` as a modifier); the rest of the command word, up to
/// the first whitespace, holds no `$`, backquote or backslash.
/// Test: `a_value_the_shell_may_change_still_refuses_10567`.
pub(super) fn leads_with_use(script: &str) -> bool {
    let (braced, rest) = match script.strip_prefix("${") {
        Some(rest) => (true, rest),
        None => match script.strip_prefix('$') {
            Some(rest) => (false, rest),
            None => return false,
        },
    };
    let name_len = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    if name_len == 0 || rest.starts_with(|c: char| c.is_ascii_digit()) {
        return false;
    }
    let after = &rest[name_len..];
    let after = if braced {
        match after.strip_prefix('}') {
            Some(after) => after,
            None => return false,
        }
    } else if follows_use(after.chars().next()) {
        after
    } else {
        return false;
    };
    let word = after.split(char::is_whitespace).next().unwrap_or("");
    !word.contains(['$', '`', '\\'])
}

/// Whether `next`, the character after an unbraced `$NAME`, ends the name
/// for both bash and zsh: the end of the string, `/` or whitespace (#10567).
pub(super) fn follows_use(next: Option<char>) -> bool {
    next.is_none_or(|c| c == '/' || c.is_whitespace())
}

/// The literal `env` binds the `$NAME` or `${NAME}` at `node`, if any.
pub(super) fn bound<'e>(node: Node, src: &str, env: &'e Env) -> Option<&'e String> {
    let raw = text(node, src);
    let name = match node.kind() {
        "simple_expansion" => raw.strip_prefix('$')?,
        "expansion" => raw.strip_prefix("${")?.strip_suffix('}')?,
        _ => return None,
    };
    env.get(name)
}

/// The statements that run before `command`, outermost list first, or
/// `None` when `command` is not reached through `;`, newline and `&&` only.
fn steps_before(command: Node<'_>) -> Option<Vec<Step<'_>>> {
    let mut levels: Vec<Vec<Step>> = Vec::new();
    let mut node = command;
    loop {
        let parent = node.parent()?;
        match parent.kind() {
            "redirected_statement" if parent.child_by_field_name("body") == Some(node) => {}
            "list" => {
                let kids = named(parent);
                if kids.len() != 2 {
                    return None;
                }
                if kids[1] == node {
                    // #10567: past `||` the left side may not have run.
                    if operator(parent)? != "&&" {
                        return None;
                    }
                    let mut steps = Vec::new();
                    flatten(kids[0], &mut steps, 0);
                    levels.push(steps);
                } else if kids[0] != node {
                    return None;
                }
            }
            "program" => {
                let mut steps = Vec::new();
                for sibling in named(parent) {
                    if sibling == node {
                        break;
                    }
                    // A backgrounded statement runs in a subshell.
                    let background = sibling.next_sibling().is_some_and(|n| n.kind() == "&");
                    steps.push(if background {
                        Step::Opaque
                    } else {
                        Step::Statement(sibling)
                    });
                }
                levels.push(steps);
                break;
            }
            // #10567: a pipeline, subshell, group, loop, `if` or function body.
            _ => return None,
        }
        node = parent;
    }
    Some(levels.into_iter().rev().flatten().collect())
}

/// The `&&` or `||` joining a two-statement list.
fn operator(list: Node) -> Option<&'static str> {
    let mut cursor = list.walk();
    for child in list.children(&mut cursor) {
        if !child.is_named() && matches!(child.kind(), "&&" | "||") {
            return Some(child.kind());
        }
    }
    None
}

/// The statements of an `&&` chain, in order; any other list is opaque.
fn flatten<'t>(node: Node<'t>, steps: &mut Vec<Step<'t>>, level: usize) {
    if node.kind() != "list" {
        steps.push(Step::Statement(node));
        return;
    }
    let kids = named(node);
    if level < MAX_TREE_DEPTH && kids.len() == 2 && operator(node) == Some("&&") {
        flatten(kids[0], steps, level + 1);
        flatten(kids[1], steps, level + 1);
    } else {
        steps.push(Step::Opaque);
    }
}

/// Apply a statement of plain literal assignments (`S=/a`, `A=x S=y`) to
/// `env`, or answer `false` when it is anything else.
///
/// What: #10567 rule 2 — every name is [`resolvable`], none appends (`+=`)
/// or is an array element, and every value is a literal of [`safe_value`]
/// characters; one failing assignment fails the whole statement, since zsh
/// evaluates `X=$a[S=1]` after `S=/ok` in `S=/ok X=$a[S=1]`.
fn literal_assignments(node: Node, src: &str, env: &mut Env) -> bool {
    let assignments = match node.kind() {
        "variable_assignment" => vec![node],
        "variable_assignments" => named(node),
        _ => return false,
    };
    let mut bound = Vec::new();
    for assignment in assignments {
        let Some((name, value)) = literal_assignment(assignment, src) else {
            return false;
        };
        bound.push((name, value));
    }
    env.extend(bound);
    true
}

/// The name and literal of one plain `NAME=literal`, or `None`.
fn literal_assignment(node: Node, src: &str) -> Option<(String, String)> {
    if node.kind() != "variable_assignment" || assigns(node, src, 0) {
        return None;
    }
    let name = node
        .child_by_field_name("name")
        .filter(|n| n.kind() == "variable_name")?;
    let name = text(name, src).to_string();
    let value = node.child_by_field_name("value");
    let head_end = value.map_or(node.end_byte(), |v| v.start_byte());
    let appends = src
        .get(node.start_byte()..head_end)
        .is_none_or(|h| h.ends_with("+="));
    let literal = match value {
        None => Some(String::new()),
        Some(v) => render(v, src).1,
    }?;
    (!appends && resolvable(&name) && safe_value(&literal)).then_some((name, literal))
}

/// Whether `command` reads its words with no prefix assignment and no word
/// that assigns while the outer shell expands it.
fn plain_command(command: Node, src: &str) -> bool {
    !assigns(command, src, 0)
        && !named(command)
            .iter()
            .any(|c| c.kind() == "variable_assignment")
}

/// Whether expanding `node` may assign a variable: arithmetic, a `${NAME=…}`
/// or `${NAME:=…}` form, or a `{NAME}>` redirect (refused wherever `}>` or
/// `}<` appears).
fn assigns(node: Node, src: &str, level: usize) -> bool {
    if level > MAX_TREE_DEPTH {
        return true;
    }
    let raw = text(node, src);
    let found = match node.kind() {
        "arithmetic_expansion" => true,
        "expansion" => raw.contains('='),
        "file_redirect" | "heredoc_redirect" | "herestring_redirect" => raw.starts_with('{'),
        // `{NAME}>file` stores a descriptor number in `NAME`.
        _ => ["$[", "$((", "}>", "}<"].iter().any(|t| raw.contains(t)),
    };
    found || named(node).into_iter().any(|c| assigns(c, src, level + 1))
}

/// A literal the shell would neither glob, tilde-expand nor split.
fn safe_value(value: &str) -> bool {
    value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || " /._+,:@%-".contains(c))
}

/// A name the shell leaves alone: an uppercase first letter, then letters,
/// digits and `_`, and not shell-managed. #10567: zsh's lowercase special
/// parameters (`path`, `status`, `functions`) are never resolved.
fn resolvable(name: &str) -> bool {
    let managed_prefix = ["BASH", "ZSH", "COMP_", "READLINE_", "HIST"]
        .iter()
        .any(|p| name.starts_with(p));
    name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !managed_prefix
        && !MANAGED.split_whitespace().any(|m| m == name)
}
