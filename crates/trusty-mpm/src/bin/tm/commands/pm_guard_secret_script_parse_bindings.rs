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
use crate::commands::pm_guard_secret_read::command_basename;

/// Variable name to the literal value bash will expand it to.
pub(super) type Env = HashMap<String, String>;

/// Builtins and keywords that may set a variable but cannot make one
/// readonly: they drop every binding made before them.
const SETTERS: &str = "read mapfile readarray getopts printf print let wait cd pushd popd \
    time vared zparseopts getln";
/// Builtins that may run code, declare or unset a variable, or change how
/// the shell reads what follows: no binding before or after them is proved.
const OPAQUE: &str = "declare typeset local export readonly unset eval source . set shopt \
    alias unalias enable builtin command exec trap compgen complete fc hash integer float \
    setopt unsetopt emulate autoload functions zmodload noglob nocorrect - coproc repeat";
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
/// Why: see the module doc. What: a binding is a plain `NAME=literal`
/// statement earlier in the same list as `command` — joined by `;`, a newline
/// or `&&`, never `||`, `|` or `&`, and never inside a subshell, group or
/// compound — with no statement between that may change `NAME`. The literal
/// has no expansion, glob or tilde ([`safe_value`]); `NAME` starts with an
/// uppercase letter and is not shell-managed ([`resolvable`]). `command`
/// itself must carry no prefix assignment and no word that assigns. A text
/// that is computed, nested in another script or runs `alias` proves nothing. Fails closed: an empty
/// map leaves every expansion as written.
/// Test: `a_same_line_literal_command_word_resolves_10567`,
/// `a_binding_that_is_not_provable_still_refuses_10567`.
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
    let mut blocked = false;
    for step in steps {
        match step {
            Step::Statement(node) if node.kind() == "comment" => {}
            Step::Statement(node) if node.kind() == "variable_assignment" => {
                assign(node, ctx.src, &mut env, &mut blocked);
            }
            Step::Statement(node) => match effect(node, ctx) {
                Effect::None => {}
                Effect::Sets => env.clear(),
                Effect::Opaque => {
                    env.clear();
                    blocked = true;
                }
            },
            Step::Opaque => {
                env.clear();
                blocked = true;
            }
        }
    }
    env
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

/// Record a `NAME=value` statement: a provable literal binds `NAME`, any
/// other value unbinds it.
fn assign(node: Node, src: &str, env: &mut Env, blocked: &mut bool) {
    if assigns(node, src, 0) {
        env.clear();
        *blocked = true;
        return;
    }
    let Some(name) = node
        .child_by_field_name("name")
        .filter(|n| n.kind() == "variable_name")
    else {
        // An array element: refuse to guess which name it touches.
        env.clear();
        *blocked = true;
        return;
    };
    let name = text(name, src).to_string();
    let value = node.child_by_field_name("value");
    let head_end = value.map_or(node.end_byte(), |v| v.start_byte());
    let appends = src
        .get(node.start_byte()..head_end)
        .is_some_and(|h| h.ends_with("+="));
    let literal = match value {
        None => Some(String::new()),
        Some(v) => render(v, src).1,
    };
    match literal.filter(|v| safe_value(v)) {
        Some(v) if !*blocked && !appends && resolvable(&name) => {
            env.insert(name, v);
        }
        _ => {
            env.remove(&name);
        }
    }
}

/// What a statement between a binding and the use may do to variables.
enum Effect {
    /// Nothing: an external command or a builtin that sets no variable.
    None,
    /// It may set a variable ([`SETTERS`], an assigning expansion).
    Sets,
    /// Unknown: it may run code or make a variable readonly.
    Opaque,
}

/// The [`Effect`] of one statement other than an assignment.
fn effect(node: Node, ctx: &Ctx) -> Effect {
    let command = match node.kind() {
        "command" => node,
        "redirected_statement" => match node.child_by_field_name("body") {
            Some(body) if body.kind() == "command" => body,
            _ => return Effect::Opaque,
        },
        _ => return Effect::Opaque,
    };
    if named(command)
        .iter()
        .any(|c| c.kind() == "variable_assignment")
    {
        return Effect::Opaque;
    }
    let Some(word) = command
        .child_by_field_name("name")
        .and_then(|n| render(n, ctx.src).1)
    else {
        return Effect::Opaque;
    };
    let program = command_basename(&word);
    let listed = |list: &str| list.split_whitespace().any(|w| w == program);
    if listed(OPAQUE) || ctx.functions.contains(&program) || ctx.functions.contains(&word) {
        return Effect::Opaque;
    }
    if listed(SETTERS) || assigns(node, ctx.src, 0) {
        return Effect::Sets;
    }
    Effect::None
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
