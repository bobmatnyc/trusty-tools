//! Variables a command assigns itself, for the live-root delete rule (#12231).
//!
//! Why: `d=/x; rm -rf "$d"` names its target as surely as `rm -rf /x`, and
//! refusing it would refuse the most common way a cleanup is written. A
//! variable assigned anywhere else — an earlier command, a loop, `read`, a
//! branch that may not run — holds a value the guard cannot know.
//! What: [`VarTracker`] follows the plain assignments of one command in walk
//! order, with the same operator rules [`CwdTracker`] applies to a `cd`: a
//! binding counts only when it surely ran for the command that reads it. A
//! name binds only when the command assigns it exactly once, as a plain
//! `NAME=value` step, and nothing else in the command can assign it
//! ([`Trust`]). A value binds when it is literal after the known
//! substitutions, or when it is exactly `$(mktemp …)`. A binding made after
//! `then`, `else`, `elif` or `do` ([`Step::Branch`]) holds only until that
//! arm or body ends, since the branch may not run.
//! Test: `refuses_a_literal_variable_naming_a_live_root_12231`,
//! `allows_a_literal_variable_naming_no_live_root_12231`,
//! `refuses_a_variable_reassigned_or_not_surely_assigned_12231`,
//! `refuses_a_variable_bound_only_inside_a_branch_12231`.
//!
//! [`CwdTracker`]: crate::commands::pm_guard_bash::main_checkout::cd_tracking::CwdTracker

use std::collections::{HashMap, HashSet};

use crate::commands::hook_rewrite::first_command_token;
use crate::commands::pm_guard_bash::PathEnv;
use crate::commands::pm_guard_bash::shell_groups::{Branch, Sep, Step};

/// The variables `resolve_target_path` expands from the environment.
pub(super) const ENV_NAMES: &[&str] = &["TMPDIR", "TMP", "HOME", "PWD"];

/// Builtins that assign a variable named by a bare word (`for d in`,
/// `read d`, `unset d`, `printf -v d`).
const ASSIGNING_WORDS: &[&str] = &[
    "for",
    "select",
    "read",
    "mapfile",
    "readarray",
    "getopts",
    "unset",
    "declare",
    "typeset",
    "local",
    "export",
    "readonly",
    "let",
    "printf",
    "wait",
];

/// What a bound variable holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Value {
    /// A literal path text; `$TMPDIR`, `$TMP` and `$HOME` already expanded.
    Literal(String),
    /// A fresh directory or file `mktemp` made in this command.
    Mktemp,
}

/// Which names the command may bind: assigned exactly once, as a plain step,
/// and by nothing else in the command.
pub(super) struct Trust {
    plain: HashMap<String, usize>,
    /// Per name, how many times the command names it in an assigning position
    /// ([`assignment_mentions`]).
    mentions: HashMap<String, usize>,
    /// A `source`/`.` step can assign any name.
    poisoned: bool,
    parsed: bool,
    words: HashSet<String>,
    assigning: bool,
}

impl Trust {
    /// Read `command` once, before the walk.
    pub(super) fn new(command: &str, steps: &[Step], parsed: bool) -> Self {
        let mut plain: HashMap<String, usize> = HashMap::new();
        let mut poisoned = false;
        for step in steps {
            let Step::Command(text) = step else { continue };
            if matches!(
                first_command_token(text.trim()).as_deref(),
                Some("source" | ".")
            ) {
                poisoned = true;
            }
            for (name, _) in parse_assignment(text).unwrap_or_default() {
                *plain.entry(name).or_default() += 1;
            }
        }
        let words: HashSet<String> = command
            .split(|c: char| c.is_whitespace() || ";&|(){}\"'`".contains(c))
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect();
        let assigning = ASSIGNING_WORDS.iter().any(|w| words.contains(*w));
        Self {
            plain,
            mentions: assignment_mentions(command),
            poisoned,
            parsed,
            words,
            assigning,
        }
    }

    /// Whether `name` may bind: one plain assignment, and no other form in
    /// the command that could assign it.
    pub(super) fn trusted(&self, name: &str) -> bool {
        self.parsed
            && !self.poisoned
            && self.plain.get(name) == Some(&1)
            && self.mentions.get(name) == Some(&1)
            && !(self.assigning && self.words.contains(name))
    }

    /// Whether the command assigns `name` in any form at all.
    pub(super) fn assigns(&self, name: &str) -> bool {
        self.poisoned
            || self.plain.contains_key(name)
            || self.mentions.contains_key(name)
            || (self.assigning && self.words.contains(name))
    }
}

/// Per name, how many times `command` names it in an assigning position:
/// `name=`, `name+=`, `name:=` (inside `${…}`) or `name[`, not preceded by
/// `$` or `-`. A name is a whole run of name characters.
///
/// What: one pass over `command`, so the guard's cost stays linear in it.
/// #12231: the per-name rescan this replaces ran once per delete target and
/// made a 2.3 MB `rm` take minutes.
/// Test: `assignment_mentions_counts_assigning_positions_only_12231`;
/// end to end, `pm_guard_reads_a_megabyte_tool_input_and_decides_on_its_content`.
fn assignment_mentions(command: &str) -> HashMap<String, usize> {
    let bytes = command.as_bytes();
    let mut out: HashMap<String, usize> = HashMap::new();
    let mut at = 0;
    while at < bytes.len() {
        if !is_name_byte(bytes[at]) {
            at += 1;
            continue;
        }
        let end = at + bytes[at..].iter().take_while(|b| is_name_byte(**b)).count();
        let before = at.checked_sub(1).map(|i| bytes[i]);
        let rest = &command[end..];
        if !before.is_some_and(|b| b == b'$' || b == b'-')
            && (rest.starts_with('=')
                || rest.starts_with("+=")
                || rest.starts_with(":=")
                || rest.starts_with('['))
            && is_name(&command[at..end])
        {
            *out.entry(command[at..end].to_string()).or_default() += 1;
        }
        at = end;
    }
    out
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Whether `s` is a shell variable name.
pub(super) fn is_name(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| !b.is_ascii_digit()) && s.bytes().all(is_name_byte)
}

/// An assignment's right-hand side as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Raw {
    /// Unquoted by `shlex`.
    Text(String),
    /// Exactly `$(mktemp …)`, quoted or not, or the backtick form.
    Mktemp,
}

/// The `NAME=value` pairs of a step that is nothing but assignments.
///
/// What: `None` for any other step. `tmp=$(mktemp -d)` and its quoted and
/// backtick forms come back as [`Raw::Mktemp`] when the substitution holds no
/// other expansion or operator.
pub(super) fn parse_assignment(text: &str) -> Option<Vec<(String, Raw)>> {
    let trimmed = text.trim();
    let (name, rhs) = trimmed.split_once('=')?;
    if is_name(name) && is_mktemp(rhs) {
        return Some(vec![(name.to_string(), Raw::Mktemp)]);
    }
    let argv = shlex::split(trimmed)?;
    if argv.is_empty() {
        return None;
    }
    argv.iter()
        .map(|word| {
            let (name, value) = word.split_once('=')?;
            is_name(name).then(|| (name.to_string(), Raw::Text(value.to_string())))
        })
        .collect()
}

/// Whether `rhs` is exactly one `mktemp` substitution with plain arguments.
fn is_mktemp(rhs: &str) -> bool {
    let rhs = rhs
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .unwrap_or(rhs);
    let body = rhs
        .strip_prefix("$(")
        .and_then(|r| r.strip_suffix(')'))
        .or_else(|| rhs.strip_prefix('`').and_then(|r| r.strip_suffix('`')));
    body.is_some_and(|body| {
        (body == "mktemp" || body.starts_with("mktemp "))
            && !body.contains(['$', '`', '(', ')', ';', '&', '|', '<', '>', '"', '\''])
    })
}

/// An assignment waiting for the operator after it.
struct Pending {
    pairs: Vec<(String, Value)>,
    /// Ran unconditionally: not behind `&&`/`||` or in a skippable group.
    sure: bool,
    /// Not the right operand of `||`.
    head: bool,
}

/// The state a child shell restores when it ends.
struct Frame {
    bound: HashMap<String, Value>,
    broken: Vec<String>,
    prev: Option<Sep>,
}

/// The names surely bound before each command of a walk (#12231).
pub(super) struct VarTracker<'a> {
    trust: Trust,
    env: &'a PathEnv,
    bound: HashMap<String, Value>,
    /// Bound after `&&`; unbound again at the first other operator.
    broken: Vec<String>,
    prev: Option<Sep>,
    pending: Option<Pending>,
    stack: Vec<Frame>,
    /// One entry per open brace group: whether it may not run at all.
    groups: Vec<bool>,
    /// How many `then`/`do` bodies are open (#12231).
    depth: usize,
    /// Names bound inside a branch, with the depth they were bound at.
    scoped: Vec<(usize, String)>,
}

impl<'a> VarTracker<'a> {
    pub(super) fn new(trust: Trust, env: &'a PathEnv) -> Self {
        Self {
            trust,
            env,
            bound: HashMap::new(),
            broken: Vec::new(),
            prev: None,
            pending: None,
            stack: Vec::new(),
            groups: Vec::new(),
            depth: 0,
            scoped: Vec::new(),
        }
    }

    /// What `name` surely holds here, if the command bound it.
    pub(super) fn bound(&self, name: &str) -> Option<&Value> {
        self.bound.get(name)
    }

    /// Whether the command assigns `name` in any form.
    pub(super) fn assigns(&self, name: &str) -> bool {
        self.trust.assigns(name)
    }

    /// Read one step, before the `cd` tracker consumes it.
    pub(super) fn step(&mut self, step: &Step) {
        match step {
            Step::Enter => {
                self.settle(None);
                self.stack.push(Frame {
                    bound: self.bound.clone(),
                    broken: std::mem::take(&mut self.broken),
                    prev: self.prev.take(),
                });
            }
            Step::Leave => {
                self.settle(None);
                if let Some(frame) = self.stack.pop() {
                    self.bound = frame.bound;
                    self.broken = frame.broken;
                    self.prev = frame.prev;
                }
            }
            Step::Then(sep) => {
                self.settle(Some(*sep));
                self.prev = Some(*sep);
            }
            Step::Not => {}
            Step::OpenGroup => {
                let skippable = self.may_not_run() || self.prev.is_some_and(|s| s != Sep::Seq);
                self.groups.push(skippable);
            }
            Step::CloseGroup => {
                self.groups.pop();
            }
            // #12231: a branch may not run, so what it binds ends with it.
            Step::Branch(branch) => {
                self.settle(None);
                match branch {
                    Branch::Opens => self.depth += 1,
                    Branch::Else => self.unscope(self.depth),
                    Branch::Elif => {
                        self.unscope(self.depth);
                        self.depth = self.depth.saturating_sub(1);
                    }
                }
            }
            Step::Command(text) => {
                self.settle(None);
                if matches!(
                    first_command_token(text.trim()).as_deref(),
                    Some("fi" | "done")
                ) {
                    self.unscope(self.depth);
                    self.depth = self.depth.saturating_sub(1);
                }
                self.assign(text);
            }
        }
    }

    /// Record the assignments of `text`, if it is nothing else.
    fn assign(&mut self, text: &str) {
        // A pipeline stage runs in a subshell; its assignment ends there.
        if self.prev == Some(Sep::Pipe) {
            return;
        }
        let Some(pairs) = parse_assignment(text) else {
            return;
        };
        let pairs = pairs
            .into_iter()
            .filter(|(name, _)| self.trust.trusted(name))
            .filter_map(|(name, raw)| {
                let value = match raw {
                    Raw::Mktemp => Value::Mktemp,
                    Raw::Text(text) => Value::Literal(self.literal(&text)?),
                };
                Some((name, value))
            })
            .collect();
        self.pending = Some(Pending {
            pairs,
            sure: !self.may_not_run() && !matches!(self.prev, Some(Sep::And | Sep::Or)),
            head: self.prev != Some(Sep::Or),
        });
    }

    /// `text` as a literal path once bound names and the environment are
    /// substituted; `None` when anything else would expand.
    fn literal(&self, text: &str) -> Option<String> {
        let mut out = text.to_string();
        if out == "~" || out.starts_with("~/") {
            out = format!("{}{}", self.env.home.as_deref()?, &out[1..]);
        }
        let mut names: Vec<String> = Vec::new();
        for (at, _) in out.match_indices('$') {
            let (name, _) = reference_at(&out[at..])?;
            names.push(name);
        }
        for name in names {
            let value = match self.bound.get(&name) {
                Some(Value::Literal(v)) => v.clone(),
                Some(Value::Mktemp) => return None,
                None if self.assigns(&name) || name == "PWD" => return None,
                None => match name.as_str() {
                    "TMPDIR" => self.env.tmpdir.clone()?,
                    "TMP" => self.env.tmp.clone()?,
                    "HOME" => self.env.home.clone()?,
                    _ => return None,
                },
            };
            out = replace_reference(&out, &name, &value);
        }
        let unsafe_char = |c: char| c.is_whitespace() || "$`*?[]{}()|;&<>\"'\\".contains(c);
        (!out.contains(unsafe_char) && !out.split([':', '/']).any(|c| c.starts_with('~')))
            .then_some(out)
    }

    /// Unbind every name bound at `level` or deeper.
    fn unscope(&mut self, level: usize) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.scoped)
            .into_iter()
            .partition(|(at, _)| *at >= level);
        self.scoped = kept;
        for (_, name) in gone {
            self.bound.remove(&name);
        }
    }

    /// Bind `pairs`, remembering those bound inside a branch.
    fn bind(&mut self, pairs: Vec<(String, Value)>) {
        if self.depth > 0 {
            let depth = self.depth;
            self.scoped
                .extend(pairs.iter().map(|(name, _)| (depth, name.clone())));
        }
        self.bound.extend(pairs);
    }

    fn may_not_run(&self) -> bool {
        self.groups.last().copied().unwrap_or(false)
    }

    /// Apply a pending assignment now that the operator after it is known.
    fn settle(&mut self, sep: Option<Sep>) {
        if let Some(pending) = self.pending.take() {
            match sep {
                Some(Sep::Pipe | Sep::Background) => {}
                _ if pending.sure => self.bind(pending.pairs),
                Some(Sep::And) if pending.head => {
                    self.broken
                        .extend(pending.pairs.iter().map(|(n, _)| n.clone()));
                    self.bind(pending.pairs);
                }
                _ => {}
            }
        }
        if sep.is_some_and(|sep| sep != Sep::And) {
            for name in std::mem::take(&mut self.broken) {
                self.bound.remove(&name);
            }
        }
    }
}

/// The variable `$NAME` or `${NAME}` at the start of `text`, and its length;
/// `None` for any other `$` form.
pub(super) fn reference_at(text: &str) -> Option<(String, usize)> {
    let rest = text.strip_prefix('$')?;
    if let Some(inner) = rest.strip_prefix('{') {
        let end = inner.find('}')?;
        let name = &inner[..end];
        return is_name(name).then(|| (name.to_string(), end + 3));
    }
    let len = rest.bytes().take_while(|b| is_name_byte(*b)).count();
    let name = &rest[..len];
    is_name(name).then(|| (name.to_string(), len + 1))
}

/// `text` with every `$name` and `${name}` replaced by `value`.
pub(super) fn replace_reference(text: &str, name: &str, value: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with('$')
            && let Some((found, len)) = reference_at(&text[i..])
            && found == name
        {
            out.push_str(value);
            i += len;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        out.push(ch);
        i += ch.len_utf8().max(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::assignment_mentions;

    /// #12231: the one-pass count keeps the per-name rule — `=`, `+=`, `:=`
    /// and `[` after a whole name, never after `$` or `-` or inside a longer
    /// name.
    #[test]
    fn assignment_mentions_counts_assigning_positions_only_12231() {
        let counts = assignment_mentions(
            "d=/x; d+=y; ${e:=1} f[0]=a; $g=1 -h=1 xd=1 dx=1 é=1 9n=1 d ==1 rm -rf $d",
        );
        let count = |name: &str| counts.get(name).copied().unwrap_or(0);
        assert_eq!(count("d"), 2);
        assert_eq!(count("e"), 1);
        assert_eq!(count("f"), 1);
        assert_eq!(count("xd"), 1);
        assert_eq!(count("dx"), 1);
        for name in ["g", "h", "9n", "rm", "x"] {
            assert_eq!(count(name), 0, "`{name}`");
        }
    }
}
