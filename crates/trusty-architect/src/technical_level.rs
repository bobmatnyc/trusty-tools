//! The owner's technical level for owner-facing text: the port of `technical_level.py` (#12028).
//!
//! Why: the Architect's chat, dashboard items and briefs are written at a
//! level the owner sets in `meta/settings.technical_level`; the hook, the
//! dashboard and `level_lint` all read it through this one table.
//! What: [`LEVELS`] (lowest to highest), [`DEFAULT`] and [`rule`] (the
//! one-line rule per level) are the script's tables; [`normalize`] maps any
//! value outside [`LEVELS`] to [`DEFAULT`]; [`below_engineer`] is true for the
//! levels `level_lint` checks; [`line()`] is the hook text; [`read`] returns the
//! stored level through the dashboard store, [`DEFAULT`] when the document or
//! key is missing or holds anything else.
//! #13855: [`speaker`] names the secondary user of a marked prompt,
//! [`read_user`] reads that user's level (never the owner's), and
//! [`line_for`] names the user in the hook text.
//! Test: `technical_level_recordings_replay_clean_against_the_port`,
//! `secondary_user_level_line_matches_the_bundled_python`.

use std::path::Path;

use serde_json::Value;

use crate::dashboard::DashError;
use crate::dashboard::store::{Format, Store};
use crate::hooks::pending_dedupe::SECONDARY_USER;
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{is_space, lstrip, strip};
use crate::pyval::get;
use crate::secondary::sender::is_handle;

/// The six levels, lowest to highest (`LEVELS`).
pub const LEVELS: [&str; 6] = [
    "non-technical",
    "vibe-coder",
    "pm",
    "engineer",
    "senior-engineer",
    "cto",
];

/// The level for an unset, missing or unknown value (`DEFAULT`).
pub const DEFAULT: &str = "pm";

const RULES: [&str; 6] = [
    "everyday words, business impact, 2-3 sentences, no paths, SHAs, flags or tool names",
    "product words (app, deploy, repo), what the user sees, 3-4 sentences, no line numbers, SHAs or flags",
    "outcome, cost, risk, reversibility, 4-6 sentences; issue and PR links ok, no file paths, SHAs, flags or job names",
    "full technical terms, module names, root cause and trade-offs, 6-10 sentences with a short evidence list",
    "design trade-offs, failure modes, rollout and rollback, file:line evidence, blast radius",
    "risk to production and customers, cost, reversibility, the contract at stake; line detail stays in the brief",
];

/// Why [`read`] could not answer: the store raised something other than
/// "not found" (the script's `StoreError` propagates).
#[derive(Debug, thiserror::Error)]
pub enum LevelError {
    /// `DASHBOARD_FORMAT` names neither `dir` nor `jsonl`.
    #[error("DASHBOARD_FORMAT={0}: use dir or jsonl")]
    Format(String),
    /// The store refused or could not read `meta/settings`.
    #[error(transparent)]
    Store(#[from] DashError),
}

fn index(level: &str) -> Option<usize> {
    LEVELS.iter().position(|l| *l == level)
}

/// `normalize(value)`: `value` when it is one of [`LEVELS`], else [`DEFAULT`].
pub fn normalize(value: &str) -> &'static str {
    index(value).map_or(DEFAULT, |i| LEVELS[i])
}

/// `below_engineer(level)`: true for `non-technical`, `vibe-coder` and `pm`
/// after [`normalize`].
pub fn below_engineer(level: &str) -> bool {
    index(normalize(level)) < index("engineer")
}

/// The one-line rule of `level` after [`normalize`] (`RULES[level]`).
pub fn rule(level: &str) -> &'static str {
    index(normalize(level)).map_or("", |i| RULES[i])
}

/// `line(level)`: `TECH LEVEL: <level> (<rule>)` after [`normalize`].
///
/// Test: `hook_level_label_matches_the_bundled_python`.
pub fn line(level: &str) -> String {
    line_for(level, None)
}

/// `line(level, who)`: [`line()`], the rule followed by
/// `; secondary user <who>, not the owner's level` when `who` is non-empty.
///
/// Test: `secondary_user_level_line_matches_the_bundled_python`.
pub fn line_for(level: &str, who: Option<&str>) -> String {
    // #13855: the bundled line(level, who) names the secondary user it applies to.
    let whom = who.filter(|w| !w.is_empty()).map_or_else(String::new, |w| {
        format!("; secondary user {w}, not the owner's level")
    });
    // #12291: the bundled technical_level.py label, not the Architect checkout's `TECHNICAL LEVEL`.
    format!("TECH LEVEL: {} ({}{whom})", normalize(level), rule(level))
}

/// `UNNAMED`: the name of a marked prompt whose name does not parse; it reads [`DEFAULT`].
pub const UNNAMED: &str = "(unnamed)";

/// Why: #13855: any prompt with the marker is a secondary user's, so it
/// never reads at the owner's level.
/// What: `speaker(prompt)`: `None` unless `prompt`, left-stripped, starts with
/// [`SECONDARY_USER`]. The name is the text before the first ` via ` with no
/// `]` before it (`^\[SECONDARY USER ([^\]]*?) via `), stripped and cut to 64
/// characters; no such text, or an empty name, is [`UNNAMED`].
/// Test: `secondary_user_level_line_matches_the_bundled_python`.
pub fn speaker(prompt: &str) -> Option<String> {
    let rest = lstrip(prompt).strip_prefix(SECONDARY_USER)?;
    let name = rest
        .find(" via ")
        .filter(|&i| !rest[..i].contains(']'))
        .map(|i| strip(&rest[..i]).chars().take(64).collect::<String>())
        .unwrap_or_default();
    Some(if name.is_empty() {
        UNNAMED.to_owned()
    } else {
        name
    })
}

/// Why: #13855 (TL-5, TL-8): a secondary user reads at their own level; the
/// owner's setting is never consulted.
/// What: `read_user(name, users_dir)`: [`DEFAULT`] for a name outside the
/// handle rule (`USER_NAME`, whose `$` also admits one trailing newline). Else
/// the first `registry.json` entry with this `name` and a non-null
/// `technical_level`, through [`normalize`]; with none, the first
/// `Technical level:` line of `<name>.md`, lower-cased and normalized; with
/// neither, [`DEFAULT`]. An unreadable or malformed file holds no level.
/// Test: `secondary_user_level_line_matches_the_bundled_python`,
/// `read_user_matches_the_bundled_python`.
pub fn read_user(name: &str, users_dir: &Path) -> &'static str {
    if !is_handle(name) && !name.strip_suffix('\n').is_some_and(is_handle) {
        return DEFAULT;
    }
    match registry_level(name, users_dir) {
        Some(PyValue::Str(s)) => normalize(&s),
        Some(_) => DEFAULT,
        None => read_text(&users_dir.join(format!("{name}.md")))
            .and_then(|t| profile_level(&t))
            .map_or(DEFAULT, |l| normalize(&l)),
    }
}

/// A file as Python's text mode reads it: UTF-8, `\r\n` and `\r` read as `\n`.
fn read_text(path: &Path) -> Option<String> {
    let text = String::from_utf8(std::fs::read(path).ok()?).ok()?;
    Some(text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `_registry_level(name, users_dir)`: the `technical_level` of the first
/// `users` entry named `name` that has one; `None` for no file, bad JSON, no
/// such entry, or a JSON `null` (which `read_user` treats as unset).
fn registry_level(name: &str, users_dir: &Path) -> Option<PyValue> {
    let doc = loads(&read_text(&users_dir.join("registry.json"))?).ok()?;
    let PyValue::Dict(_) = doc else {
        return None;
    };
    let Some(PyValue::List(users)) = get(&doc, "users") else {
        return None;
    };
    users
        .iter()
        .find(|u| {
            matches!(u, PyValue::Dict(_))
                && matches!(get(u, "name"), Some(PyValue::Str(n)) if n.as_str() == name)
                && get(u, "technical_level").is_some()
        })
        .and_then(|u| get(u, "technical_level"))
        .filter(|v| !matches!(v, PyValue::Null))
        .cloned()
}

/// The label of `PROFILE_LINE`, matched case-insensitively.
const LABEL: &str = "technical level:";

/// Python's `IGNORECASE` match of the ASCII pattern character `p` against `c`
/// (`İ` and `ı` match `i`, `ſ` matches `s`, the Kelvin sign matches `k`).
fn fold_eq(p: char, c: char) -> bool {
    c.to_ascii_lowercase() == p
        || matches!(
            (p, c),
            ('i', '\u{130}' | '\u{131}') | ('s', '\u{17f}') | ('k', '\u{212a}')
        )
}

/// `[a-z-]` under `IGNORECASE`.
fn level_char(c: char) -> bool {
    c.is_ascii_alphabetic()
        || c == '-'
        || matches!(c, '\u{130}' | '\u{131}' | '\u{17f}' | '\u{212a}')
}

/// Why: a profile states the level in prose; the bundled reader takes the
/// first line the pattern matches.
/// What: `PROFILE_LINE.search(text)` under `re.I | re.M`: at a line start,
/// space, an optional `-` or `*`, space, `Technical level:`, space, the
/// level (`[a-z-]+`, optionally in backticks), then only space to a line end;
/// group 1 lower-cased. Each quantifier meets a disjoint class, so one greedy
/// pass per line start decides each match.
/// Test: `secondary_user_level_line_matches_the_bundled_python`,
/// `read_user_matches_the_bundled_python`.
fn profile_level(text: &str) -> Option<String> {
    let c: Vec<char> = text.chars().collect();
    let mut start = 0;
    loop {
        if let Some(level) = profile_at(&c, start) {
            return Some(level);
        }
        start += c[start..].iter().position(|&x| x == '\n')? + 1;
    }
}

/// One `PROFILE_LINE` match attempt at line start `i`.
fn profile_at(c: &[char], mut i: usize) -> Option<String> {
    let ws = |i: &mut usize| {
        while c.get(*i).is_some_and(|&x| is_space(x)) {
            *i += 1;
        }
    };
    ws(&mut i);
    if matches!(c.get(i), Some('-' | '*')) {
        i += 1;
    }
    ws(&mut i);
    for p in LABEL.chars() {
        if !c.get(i).is_some_and(|&x| fold_eq(p, x)) {
            return None;
        }
        i += 1;
    }
    ws(&mut i);
    if c.get(i) == Some(&'`') {
        i += 1;
    }
    let from = i;
    while c.get(i).is_some_and(|&x| level_char(x)) {
        i += 1;
    }
    if i == from {
        return None;
    }
    let level: String = c[from..i].iter().collect();
    if c.get(i) == Some(&'`') {
        i += 1;
    }
    let run = i;
    ws(&mut i);
    // `\s*$` under re.M: the run reaches the end, or holds a newline `$` can stop before.
    (i == c.len() || c[run..i].contains(&'\n')).then(|| level.to_lowercase())
}

/// `dashboard_store.default_format()` for a `DASHBOARD_FORMAT` value.
///
/// # Errors
/// [`LevelError::Format`] for a value other than unset, empty, `dir` or `jsonl`.
pub fn store_format(value: Option<&str>) -> Result<Format, LevelError> {
    match value {
        None | Some("") | Some("dir") => Ok(Format::Dir),
        Some("jsonl") => Ok(Format::Jsonl),
        Some(v) => Err(LevelError::Format(crate::pystr::py_repr(v))),
    }
}

/// `read(root)`: the stored level of the store at `root`.
///
/// Why: the level is a dashboard setting; every reader goes through the
/// store so a refused or other-format store is never read as unset.
/// What: `meta/settings` → `technical_level`, through [`normalize`] when it
/// is a string; a missing document, a missing key or a non-string value is
/// [`DEFAULT`].
/// Test: `technical_level_recordings_replay_clean_against_the_port`.
///
/// # Errors
/// [`LevelError::Store`] for any store error but "not found".
pub fn read(root: &Path, format: Format) -> Result<&'static str, LevelError> {
    match Store::new(root, format).get("meta", "settings") {
        Ok(doc) => Ok(match doc.data.get("technical_level") {
            Some(Value::String(s)) => normalize(s),
            _ => DEFAULT,
        }),
        Err(DashError::NotFound(_)) => Ok(DEFAULT),
        Err(e) => Err(e.into()),
    }
}
