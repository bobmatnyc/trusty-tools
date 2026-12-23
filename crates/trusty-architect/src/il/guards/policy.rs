//! G1 policy conflicts and G-4 supersession links (`datg_guards.py`, #12298).
//!
//! Why: a policy file CLAUDE.md imports is read at every session start, and a
//! stale one can restate a cap the owner changed (#10800 G1); a ruling's
//! `superseded_by` link can point at nothing (#10960 G-4).
//! What: [`policy_files`] walks CLAUDE.md, `.claude/CLAUDE.md` and
//! CLAUDE.local.md and their `@path` imports five hops deep; [`policy_flags`]
//! compares each `<number> <resource>` line with the current owner rulings;
//! [`supersession_flags`] flags a link whose successor is not an owner ruling.
//! Test: `guards_golden_replays_against_the_port` (the `policy-` and `supersession-` cases).

use std::collections::{HashSet, VecDeque};
use std::path::Path;

use super::rx::{self, NUM_WORDS};
use super::{
    IMPORT_DEPTH, PyResult, dget, err, hashable, index, iter_of, py_eq, read_capped, repr_of,
    str_opt, text_of,
};
use crate::architect_config::paths::expanduser;
use crate::dashboard::store::py::abspath;
use crate::il::json::Json;
use crate::il::time::parse_ts;
use crate::lifecycle::pyos::{cut, dirname, join, realpath};
use crate::pystr::{collapse_space, lstrip, parse_digits, py_repr, splitlines};

/// Words that follow a number without naming a resource.
const NOT_RESOURCE: [&str; 23] = [
    "and",
    "the",
    "for",
    "with",
    "from",
    "that",
    "this",
    "are",
    "was",
    "were",
    "not",
    "but",
    "per",
    "each",
    "more",
    "less",
    "than",
    "into",
    "out",
    "other",
    "extra",
    "additional",
    "further",
];

/// `{resource: {numbers}}` in first-seen order.
type Pairs = Vec<(String, Vec<i64>)>;

/// `_pairs(text)`: every `<number> <resource>` threshold in `text`.
fn pairs_of(text: &str) -> PyResult<Pairs> {
    let mut out: Pairs = Vec::new();
    for (num, word) in rx::pairs(text) {
        let word = word.to_lowercase();
        if NOT_RESOURCE.contains(&word.as_str()) {
            continue;
        }
        let res = if word.ends_with('s') && word.chars().count() > 3 {
            word[..word.len() - 1].to_owned()
        } else {
            word
        };
        let low = num.to_lowercase();
        let value = match NUM_WORDS.iter().position(|w| *w == low) {
            Some(i) => i as i64,
            None => {
                let digits: Vec<char> = num.chars().collect();
                match parse_digits(&digits).and_then(|n| i64::try_from(n).ok()) {
                    Some(n) => n,
                    None => {
                        return err(
                            "ValueError",
                            format!("invalid literal for int() with base 10: {}", py_repr(&num)),
                        );
                    }
                }
            }
        };
        match out.iter_mut().find(|(r, _)| *r == res) {
            Some((_, nums)) if !nums.contains(&value) => nums.push(value),
            Some(_) => {}
            None => out.push((res, vec![value])),
        }
    }
    Ok(out)
}

/// `re.sub(r"`[^`]*`", "", line)`.
fn drop_code_spans(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        match rest[open + 1..].find('`') {
            Some(close) => rest = &rest[open + 1 + close + 1..],
            None => {
                out.push_str(&rest[open..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `_imports(path, text)`: the `@path` imports outside fences and code spans, resolved from `path`'s directory.
fn imports_of(path: &str, text: &str, home: Option<&str>) -> Vec<String> {
    let mut out = Vec::new();
    let mut fence = false;
    for line in splitlines(text) {
        if lstrip(line).starts_with("```") {
            fence = !fence;
            continue;
        }
        if fence {
            continue;
        }
        for found in rx::imports(&drop_code_spans(line)) {
            let p = found.trim_end_matches(['.', ',', ';', ':', ')']);
            let p = if p.starts_with("~/") {
                expanduser(p, home)
            } else {
                p.to_owned()
            };
            out.push(if p.starts_with('/') {
                p
            } else {
                join(&dirname(path), &p)
            });
        }
    }
    out
}

/// Why: G1 reads what Claude Code reads at session start (#10800).
/// What: `policy_files(project)`: `(path, text)` of the three instruction files and every file
/// they import, breadth first, roots first; a path is read once by its `realpath`, imports are
/// followed from depth 0 to [`IMPORT_DEPTH`] - 1, and a missing, non-file or unreadable path is
/// skipped. `home` is `$HOME` for `@~/` imports.
/// Test: `guards_golden_replays_against_the_port` (`policy-conflicts-and-imports`).
pub fn policy_files(project: &str, home: Option<&str>) -> Vec<(String, String)> {
    let mut queue: VecDeque<(String, usize)> =
        ["CLAUDE.md", ".claude/CLAUDE.md", "CLAUDE.local.md"]
            .iter()
            .map(|n| (join(project, n), 0))
            .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    while let Some((path, depth)) = queue.pop_front() {
        let real = realpath(&path);
        if seen.contains(&real) || !Path::new(&real).is_file() {
            continue;
        }
        seen.insert(real.clone());
        let Some(text) = read_capped(Path::new(&real)) else {
            continue;
        };
        if depth < IMPORT_DEPTH {
            queue.extend(
                imports_of(&path, &text, home)
                    .into_iter()
                    .map(|p| (p, depth + 1)),
            );
        }
        out.push((path, text));
    }
    out
}

/// `owner_rulings(st, now)`: `(item, source)` of each answered, owner-sourced, unexpired, unsuperseded item.
fn owner_rulings(st: &Json, now: f64) -> PyResult<Vec<(Json, Json)>> {
    let mut out = Vec::new();
    for i in iter_of(dget(st, "items")?)? {
        let src = match dget(&i, "source")? {
            Some(s @ Json::Obj(_)) => s.clone(),
            _ => Json::Obj(Vec::new()),
        };
        let answered = matches!(i.get("status"), Some(Json::Str(s)) if s == "answered");
        let owner = matches!(src.get("by"), Some(Json::Str(s)) if s == "owner");
        if !answered || !owner || i.get("superseded_by").is_some() {
            continue;
        }
        let until = src
            .get("until")
            .filter(|u| u.truthy())
            .and_then(|u| parse_ts(&super::str_of(u)));
        if until.is_none_or(|u| u as f64 > now) {
            out.push((i, src));
        }
    }
    Ok(out)
}

/// `os.path.relpath(path, project)`, or `path` itself when that starts with `..`.
fn shown_path(path: &str, project: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let (full, base) = (abspath(path, &cwd), abspath(project, &cwd));
    let rel = if full == base {
        ".".to_owned()
    } else if base == "/" {
        full[1..].to_owned()
    } else {
        full.strip_prefix(&format!("{base}/"))
            .map_or_else(|| "..".to_owned(), str::to_owned)
    };
    if rel.starts_with("..") {
        path.to_owned()
    } else {
        rel
    }
}

/// Why: G1, a policy file must not restate a cap the owner changed (#10800).
/// What: `policy_flags(project, st, now)`: one FLAG line per (line, resource, ruling) where a
/// policy-file line's numbers for a resource share none with a current owner ruling's quote;
/// the first eight. No file is read when no ruling quotes a threshold.
/// Test: `guards_golden_replays_against_the_port` (the `policy-` cases).
///
/// # Errors
/// What the Python raises: a ruling with no `id`, a non-dict item, a non-iterable `items`.
pub fn policy_flags(
    project: &str,
    st: &Json,
    now: f64,
    home: Option<&str>,
) -> PyResult<Vec<String>> {
    let mut rulings = Vec::new();
    for (i, src) in owner_rulings(st, now)? {
        let owner = pairs_of(&text_of(src.get("quote")))?;
        if !owner.is_empty() {
            rulings.push((i, src, owner));
        }
    }
    if rulings.is_empty() {
        return Ok(Vec::new());
    }
    let mut flags = Vec::new();
    for (path, text) in policy_files(project, home) {
        let rel = shown_path(&path, project);
        for (n, line) in splitlines(&text).into_iter().enumerate() {
            for (res, nums) in pairs_of(line)? {
                for (i, src, owner) in &rulings {
                    let Some((_, said)) = owner.iter().find(|(r, _)| *r == res) else {
                        continue;
                    };
                    if nums.iter().any(|x| said.contains(x)) {
                        continue;
                    }
                    flags.push(format!(
                        "  FLAG policy conflict: {rel}:{} says \"{}\"; owner ruling {} says \"{}\" (owner turn: \
                         {}). The ruling holds; raise a D for the owner before following the file.",
                        n + 1,
                        cut(&collapse_space(line), 100),
                        super::str_of(index(i, "id")?),
                        str_opt(src.get("quote")),
                        str_opt(src.get("cite")),
                    ));
                }
            }
        }
    }
    flags.truncate(8);
    Ok(flags)
}

/// Why: G-4, a superseded ruling is not current, and a link to nothing needs the owner (#10960).
/// What: `supersession_flags(st)`: one FLAG line per `superseded_by` link whose successor (the
/// last item with that id) is not sourced `by: owner`.
/// Test: `guards_golden_replays_against_the_port` (the `supersession-` cases).
///
/// # Errors
/// What the Python raises: a list or dict id or link, a non-dict item or successor source.
pub fn supersession_flags(st: &Json) -> PyResult<Vec<String>> {
    let items = iter_of(dget(st, "items")?)?;
    let mut by_id: Vec<(Json, &Json)> = Vec::new();
    for i in &items {
        let id = dget(i, "id")?.cloned().unwrap_or(Json::Null);
        hashable(&id, "dict key")?;
        match by_id.iter_mut().find(|(k, _)| py_eq(k, &id)) {
            Some(slot) => slot.1 = i,
            None => by_id.push((id, i)),
        }
    }
    let empty = Json::Obj(Vec::new());
    let mut out = Vec::new();
    for i in &items {
        let Some(link) = dget(i, "superseded_by")? else {
            continue;
        };
        hashable(link, "dict key")?;
        let succ = by_id
            .iter()
            .find(|(k, _)| py_eq(k, link))
            .map(|(_, v)| *v)
            .filter(|v| v.truthy())
            .unwrap_or(&empty);
        let src = dget(succ, "source")?
            .filter(|s| s.truthy())
            .unwrap_or(&empty);
        if !matches!(dget(src, "by")?, Some(Json::Str(s)) if s == "owner") {
            out.push(format!(
                "  FLAG supersession: {} is superseded by {}, which is not an owner ruling in this ledger; \
                 confirm the current ruling with the owner.",
                str_opt(i.get("id")),
                repr_of(link)
            ));
        }
    }
    Ok(out)
}
