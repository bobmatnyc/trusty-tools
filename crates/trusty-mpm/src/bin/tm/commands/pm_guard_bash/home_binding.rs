//! Which shell text binds `HOME`, so a `~` write there cannot be placed
//! (#13068).
//!
//! Why: the guard places `~` at the hook's home. After
//! `export HOME=$HOME/.trusty-mpm`, `cp /tmp/a ~/config.toml` lands on the
//! anchor but was judged at `<home>/config.toml` and allowed. A `HOME=` word
//! that binds only a child process (`HOME=/tmp/h cargo test`, an `env` or
//! `sudo` operand, an `echo` argument) leaves the current shell's `~` alone.
//! What: [`segment`] reads one segment of a shell text (here-document data
//! bodies already blanked by the caller). It binds the current shell when:
//! - its leading words are assignments only and one assigns `HOME`, or a
//!   leading `HOME=` holds a command substitution
//!   (`HOME=`, `HOME+=`, after quote removal), or they prefix a special
//!   builtin, a function the text defines, or an unresolved program word;
//! - its program is `export`, `declare`, `typeset`, `local` or `readonly`
//!   with a `HOME=` operand; `read`, `mapfile`, `readarray` or `select`
//!   naming `HOME`; `printf -v HOME`; `getopts … HOME`; `unset … HOME`;
//!   `for HOME`;
//! - any word outside a wrapped string holds `${HOME:=` or `${HOME=`;
//! - a `HOME=` word (or an `env -i`/`-u HOME`) sits beside a shell that
//!   reads a here-document, whose body is part of this text (fail closed);
//!   round 3: the `<<` may sit anywhere in the shell's pipeline
//!   (`cat <<'EOF' | HOME=… bash`);
//! - round 3: any of the above after a function head (`f() {`,
//!   `function f`) or a case pattern (`x)` after `in` or `;;`).
//!
//! A prefix `HOME=` on a program whose own words hold a `~` binds that
//! segment ([`Binds::Segment`], fail closed). A `HOME=` word in a segment
//! that runs a wrapped string (`env HOME=… sh -c
//! '…'`) binds that string's shell ([`Binds::Child`]). [`tilde_dest_in`] then
//! finds a `~` destination among the writes of each bound text.
//! Test: `a_tilde_destination_after_a_home_binding_is_refused_13068`,
//! `a_home_binding_through_a_pipe_function_or_case_is_refused_13068`,
//! `a_child_only_home_binding_keeps_the_base_verdict_13068`,
//! `a_home_binding_reaching_a_child_shell_is_refused_13068`,
//! `a_home_default_in_a_data_heredoc_is_not_a_binding_13068`.

use super::{AnchorWrite, is_shell_name, line_words};
use crate::commands::pm_guard_bash::shell_lex::DASH_C_SHELLS;
use crate::commands::pm_guard_trust_anchor_paths::dequote;

/// Whose shell a segment's `HOME` binding reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Binds {
    /// No `HOME` binding.
    None,
    /// The shell running the segment.
    Current,
    /// The process the segment runs: the shell of its wrapped string, if
    /// any; with none, the binding reaches no `~` the guard reads.
    Child,
    /// The segment's own words: a prefix `HOME=` on a program whose words
    /// hold a `~` (fail closed; the shell expands them before the prefix).
    Segment,
}

/// Words that open a command without being its program.
const RESERVED: [&str; 10] = [
    "if", "then", "else", "elif", "do", "while", "until", "!", "time", "builtin",
];

/// Builtins whose operand `HOME=` assigns in the current shell.
const DECLARERS: [&str; 5] = ["export", "declare", "typeset", "local", "readonly"];

/// Special builtins: a prefix assignment persists in a POSIX shell.
const SPECIAL: [&str; 15] = [
    ":", ".", "source", "eval", "exec", "export", "readonly", "set", "shift", "trap", "unset",
    "return", "exit", "break", "continue",
];

/// How `segment` binds `HOME`; `inner` is the string it wraps, if any, and
/// `text` the whole shell text, read for function definitions.
pub(super) fn segment(segment: &str, inner: Option<&str>, text: &str) -> Binds {
    let raw: Vec<String> = line_words(segment)
        .into_iter()
        .filter(|w| inner.is_none_or(|i| i.trim() != w.trim()))
        .collect();
    let words = normalized(&raw);
    // #13068 round 3: the words past a function head or a case pattern too;
    // each reading can only add a binding.
    let heads = normalized(&raw[skip_heads(&raw)..]);
    if words
        .iter()
        .any(|w| w.contains("${HOME:=") || w.contains("${HOME="))
        || binds_current(&words, text)
        || binds_current(&heads, text)
    {
        return Binds::Current;
    }
    if !passes_home(&words) {
        return Binds::None;
    }
    // #13068: `HOME=… cp a ~/x` is refused with its own `~` (fail closed).
    let tilde = words.iter().any(|w| w.starts_with('~'));
    let prefixed = |words: &[String]| {
        let (at, prefix) = leading(words);
        prefix && at < words.len()
    };
    if tilde && (prefixed(&words) || prefixed(&heads)) {
        return Binds::Segment;
    }
    // #13068: a shell reading a here-document runs a body in this text;
    // round 3: the here-document may open anywhere in its pipeline.
    let shell = words.iter().any(|w| DASH_C_SHELLS.contains(&basename(w)));
    if shell && (segment.contains("<<") || pipeline_of(text, segment).contains("<<")) {
        Binds::Current
    } else {
        Binds::Child
    }
}

/// `raw` words with glued `(`, `{` and trailing `;`, `)`, `}`, `&`, `|`
/// dropped, and empty words removed.
fn normalized(raw: &[String]) -> Vec<String> {
    raw.iter()
        .map(|w| {
            w.trim_start_matches(['(', '{'])
                .trim_end_matches([';', ')', '}', '&', '|'])
                .to_owned()
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// How many leading `raw` words open a function body or a case arm rather
/// than a command (#13068 round 3): `NAME()`, `NAME ()`, `function NAME`
/// (and its `()`), a lone `{` or `(`, `case WORD in`, and a pattern word
/// ending in `)` that follows `in` or opens the segment (after `;;`). A word
/// that assigns is never a pattern, so `(HOME=x)` keeps its reading.
fn skip_heads(raw: &[String]) -> usize {
    let mut at = 0;
    while let Some(word) = raw.get(at) {
        let bare = word.trim_end_matches('{');
        let next = raw.get(at + 1).map(String::as_str);
        let inside = word.trim_start_matches('(').trim_end_matches(')');
        if word == "function" && next.is_some() {
            at += 2;
            at += usize::from(raw.get(at).is_some_and(|w| w.starts_with("()")));
        } else if bare.strip_suffix("()").is_some_and(is_shell_name) {
            at += 1;
        } else if is_shell_name(word) && next.is_some_and(|n| n.starts_with("()")) {
            at += 2;
        } else if word == "case" {
            match raw[at..].iter().position(|w| w == "in") {
                Some(offset) => at += offset + 1,
                None => break,
            }
        } else if
        // A case-arm pattern: ends in `)`, does not assign, and follows `in`
        // or opens the segment (after `;;`).
        (word.ends_with(')')
            && !is_assignment(inside)
            && (at == 0 || matches!(raw[at - 1].as_str(), "in" | ";;")))
            // A lone `{` or `(` opening a body, or a `;;` closing an arm.
            || matches!(word.as_str(), "{" | "(" | ";;")
        {
            at += 1;
        } else {
            break;
        }
    }
    at
}

/// The pipeline of `text` that holds `segment`: its line, cut at `;`, `&`
/// and `||` around the segment (#13068 round 3). The whole `text` when the
/// segment is not a slice of it or its line ends in `|` or `\` (fail closed).
fn pipeline_of<'a>(text: &'a str, segment: &str) -> &'a str {
    crate::commands::pm_guard_work_budget::spend(text.len());
    let start = (segment.as_ptr() as usize).checked_sub(text.as_ptr() as usize);
    let Some(at) = start.filter(|at| at + segment.len() <= text.len()) else {
        return text;
    };
    let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let line_end = text[at..].find('\n').map_or(text.len(), |i| at + i);
    let line = &text[line_start..line_end];
    if line.trim_end().ends_with(['|', '\\']) {
        return text;
    }
    // `||` is no pipe; read it as a cut, at the same byte offsets.
    let cuts = line.replace("||", ";;");
    let rel = at - line_start;
    let end = (rel + segment.len()).min(line.len());
    let from = cuts[..rel].rfind([';', '&']).map_or(0, |i| i + 1);
    let to = cuts[end..].find([';', '&']).map_or(line.len(), |i| end + i);
    &line[from..to]
}

/// Whether the command `words` bind `HOME` in the shell running them.
fn binds_current(words: &[String], text: &str) -> bool {
    let (at, prefix) = leading(words);
    // A substitution value the lexer may have split: fail closed.
    let split = words[..at]
        .iter()
        .any(|w| assigns_home(w) && (w.contains("$(") || w.contains('`')));
    if split {
        return true;
    }
    // #13068 round 3: a closer after the assignments (`x) HOME=…;; esac`
    // read as one segment) is no program.
    let closer = |w: &&String| matches!(w.as_str(), "esac" | "fi" | "done" | ";;");
    let Some(program) = words.get(at).filter(|w| !closer(w)) else {
        return prefix;
    };
    let name = basename(program);
    let unknown = program.starts_with(['$', '`']);
    if prefix && (SPECIAL.contains(&name) || unknown || defines_function(text, name)) {
        return true;
    }
    let ops = &words[at + 1..];
    let names_home = |w: &String| w == "HOME";
    match name {
        _ if DECLARERS.contains(&name) || unknown => ops.iter().any(|w| assigns_home(w)),
        "read" | "mapfile" | "readarray" | "select" | "unset" => ops.iter().any(names_home),
        "printf" => {
            ops.windows(2).any(|p| p[0] == "-v" && p[1] == "HOME")
                || ops.iter().any(|w| w == "-vHOME")
        }
        "getopts" => ops.get(1).is_some_and(names_home),
        "for" => ops.first().is_some_and(names_home),
        _ => false,
    }
}

/// Where the program word of `words` sits, past reserved words and leading
/// assignments, and whether one of those assigns `HOME`.
fn leading(words: &[String]) -> (usize, bool) {
    let mut at = 0;
    while words
        .get(at)
        .is_some_and(|w| RESERVED.contains(&w.as_str()))
    {
        at += 1;
    }
    let mut prefix = false;
    while let Some(word) = words.get(at).filter(|w| is_assignment(w)) {
        prefix |= assigns_home(word);
        at += 1;
    }
    (at, prefix)
}

/// Whether `words` pass a changed `HOME` to the program they run: a `HOME=`
/// word, or `env -i`, `env -u HOME`, `env --unset=HOME`.
fn passes_home(words: &[String]) -> bool {
    let env = words.iter().any(|w| basename(w) == "env");
    words.iter().enumerate().any(|(at, w)| {
        assigns_home(w)
            || (env
                && (matches!(
                    w.as_str(),
                    "-i" | "--ignore-environment" | "-uHOME" | "--unset=HOME"
                ) || (w == "HOME"
                    && at > 0
                    && matches!(words[at - 1].as_str(), "-u" | "--unset"))))
    })
}

/// Whether `word` is `NAME=…` or `NAME+=…`.
fn is_assignment(word: &str) -> bool {
    word.split_once('=')
        .is_some_and(|(left, _)| is_shell_name(left.strip_suffix('+').unwrap_or(left)))
}

/// Whether `word` assigns `HOME`.
fn assigns_home(word: &str) -> bool {
    word.starts_with("HOME=") || word.starts_with("HOME+=")
}

/// Whether `text` defines a function `name` (`name()`, `name ()`, `function name`).
fn defines_function(text: &str, name: &str) -> bool {
    is_shell_name(name)
        && (text.contains(&format!("{name}()"))
            || text.contains(&format!("{name} ()"))
            || text.contains(&format!("function {name}")))
}

/// `word`'s basename, a leading `\` dropped.
fn basename(word: &str) -> &str {
    let word = word.strip_prefix('\\').unwrap_or(word);
    word.rsplit('/').next().unwrap_or(word)
}

/// Whether `word` is `~` or starts with `~/`.
pub(super) fn is_tilde_home(word: &str) -> bool {
    word == "~" || word.starts_with("~/")
}

/// Whether a destination of `write` is a `~` word.
pub(super) fn writes_tilde(write: &AnchorWrite) -> bool {
    dest(write).is_some_and(|w| is_tilde_home(&w))
}

/// The destination word the #12322 rule judges, unquoted.
fn dest(write: &AnchorWrite) -> Option<String> {
    match write {
        AnchorWrite::File(raw) => Some(dequote(raw)),
        AnchorWrite::Into { dest, .. } | AnchorWrite::IntoUnnamed(dest) => Some(dequote(dest)),
        _ => None,
    }
}

/// The first `~` destination written in any of `scopes`; a scope whose
/// writes cannot be placed yields `~` itself (fail closed).
pub(super) fn tilde_dest_in(scopes: &[String]) -> Option<String> {
    scopes.iter().find_map(|scope| {
        let Ok(writes) = super::super::written_writes(scope) else {
            return Some("~".to_owned());
        };
        writes.iter().filter_map(dest).find(|w| is_tilde_home(w))
    })
}
