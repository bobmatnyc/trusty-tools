//! `brief_views.py`: which briefs the dashboard shows by default, which
//! brief replaces which, and where moved briefs live.
//!
//! Why: the server's `/briefs` list, the doc reader and `/media-file` call
//! these for every brief of every project; the list splits into For you and
//! Archive instead of one list of thousands of rows.
//! What: [`parse_brief`] reads one brief's title, id, word count and header
//! flags (cached on mtime and size with [`ParseCache`]);
//! [`mark_for_owner_and_replaced`] and [`mark_for_you`] set the list flags
//! on the server's rows; [`project_roots`] and [`archived_files`] find a
//! project's files in the checkout and the briefs archive. The archive root
//! is a parameter (the server resolves `ARCHITECT_BRIEFS_ARCHIVE` and
//! `briefs_archive_root`); nothing here reads the environment.
//! Known gap: a file name that is not UTF-8 is read lossily (Python keeps
//! it with surrogate escapes).
//! Test: `briefs_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 4.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::sync::Mutex;

use super::brief_scan::{brief_paths, h1, ids, int16_tail, morning, owner_mark, replaces_ids};
use super::{ViewsError, dict, dumps, get_attr, int, text};
use crate::lifecycle::pyos::{basename, isdir, join, join_all};
use crate::pyjson_load::PyValue;
use crate::pyval::{truthy, type_name};
use crate::writers::brief_ids::{drop_id, grammar, is_any_id, marker_id, split_front, try_number};

/// The header comments sit in the first lines after the front matter.
const HEAD_LINES: usize = 8;

/// `HEAD_LINES` lines of `text` after its front matter: `(for_owner, ids)`.
fn head_flags(text: &str) -> (bool, Vec<String>) {
    let (_, body) = split_front(text);
    let mut owner = false;
    let mut replaces = Vec::new();
    for ln in body.split('\n').take(HEAD_LINES) {
        owner |= owner_mark(ln);
        replaces.extend(replaces_ids(ln));
    }
    (owner, replaces)
}

/// An `OSError` as the Python raises it on `path`.
pub(crate) fn os_err(e: &std::io::Error, path: &str) -> ViewsError {
    ViewsError::new(
        crate::writers::os_class(e),
        crate::writers::errno_text(e, path),
    )
}

/// `open(path, encoding="utf-8", errors="replace").read()`.
pub(crate) fn read_lossy(path: &str) -> Result<String, ViewsError> {
    let bytes = std::fs::read(path).map_err(|e| os_err(&e, path))?;
    Ok(crate::writers::universal_newlines(
        String::from_utf8_lossy(&bytes).into_owned(),
    ))
}

/// The brief fields of `text`, as `parse_brief` builds them.
fn parse_text(src: &str) -> PyValue {
    let (_, body) = split_front(src);
    let heading = h1(body);
    let h1_id = heading.as_deref().and_then(|h| {
        let rest = drop_id(h);
        (rest.len() != h.len()).then(|| h[..if h.starts_with('M') { 6 } else { 5 }].to_owned())
    });
    let (owner, replaces) = head_flags(src);
    let words = body
        .split(crate::pystr::is_space)
        .filter(|w| !w.is_empty())
        .count();
    dict(vec![
        (
            "title",
            heading
                .as_deref()
                .map_or(PyValue::Null, |h| text(drop_id(h))),
        ),
        (
            "brief_id",
            marker_id(src).or(h1_id).map_or(PyValue::Null, PyValue::Str),
        ),
        ("words", int(i64::try_from(words).unwrap_or(i64::MAX))),
        ("for_owner", PyValue::Bool(owner)),
        (
            "replaces",
            PyValue::List(replaces.into_iter().map(PyValue::Str).collect()),
        ),
    ])
}

/// A cached parse: `((mtime_ns, size), parsed)`.
type Parsed = ((i128, u64), PyValue);

/// `_PARSED`: real path to its cached parse.
#[derive(Debug, Default)]
pub struct ParseCache(Mutex<HashMap<String, Parsed>>);

/// Why: the server parses every brief on every `/briefs` build; a body is
/// read again only when its file changed (`parse_brief`).
/// What: `os.stat`, then the cached answer when mtime (ns) and size are the
/// ones it was parsed at, else the file read as UTF-8 with replacement and
/// universal newlines: `{title, brief_id, words, for_owner, replaces}`.
/// `title` is the first H1 (`re.M` search, `MBxxxx: ` dropped) or `None`;
/// `brief_id` is the marker line's id, else the H1's.
/// Test: `briefs_matches_python_goldens` (`parse-*` cases),
/// `parse_cache_keeps_an_answer_until_mtime_or_size_change`.
///
/// # Errors
/// The `OSError` `os.stat` or `open` raises.
pub(crate) fn parse_brief(real: &str, cache: Option<&ParseCache>) -> Result<PyValue, ViewsError> {
    let st = std::fs::metadata(real).map_err(|e| os_err(&e, real))?;
    let key = (
        i128::from(st.mtime()) * 1_000_000_000 + i128::from(st.mtime_nsec()),
        st.size(),
    );
    if let Some(c) = cache
        && let Ok(map) = c.0.lock()
        && let Some((k, v)) = map.get(real)
        && *k == key
    {
        return Ok(v.clone());
    }
    let out = parse_text(&read_lossy(real)?);
    if let Some(c) = cache
        && let Ok(mut map) = c.0.lock()
    {
        map.insert(real.to_owned(), (key, out.clone()));
    }
    Ok(out)
}

/// `d[key]` with Python's `KeyError` / `TypeError`.
pub(crate) fn item<'a>(d: &'a PyValue, key: &str) -> Result<&'a PyValue, ViewsError> {
    crate::writers::brief_ids::field(d, key).map_err(|line| last_line(&line))
}

/// A traceback's last line `Class: message` as a [`ViewsError`].
pub(crate) fn last_line(line: &str) -> ViewsError {
    let (class, msg) = line.split_once(": ").unwrap_or((line, ""));
    ViewsError::new(class.rsplit('.').next().unwrap_or(class), msg)
}

/// `brief_ids.number(v)` at the 2b2096bf06 freeze.
///
/// Why: a base-34 `MB` id (one past `MBffff`) is not hex, and reading it as
/// hex either fails or collides with an old id's number.
/// What: an id string reads through [`try_number`]; any other string (only a
/// synthetic row carries one) reads as the freeze's unguarded `number` does:
/// `MR` then base 34, a `B` lead or all-hex tail as `int(v[-4:], 16)`, else
/// `SPACE` + base 34. A non-string is the `TypeError` the slice raises.
/// Test: `briefs_matches_python_goldens` (`mark-base34`, `mark-id-not-hex`, `mark-id-loose-hex`).
// #12294: was `int(v[-4:], 16)` only, which misread base-34 ids.
// #12717: crate-visible so the served routes skip a row it cannot read.
pub(crate) fn number(v: &PyValue) -> Result<i64, ViewsError> {
    let b34 = |d: &str| {
        grammar::b34(d)
            .map(i64::from)
            .map_err(|e| ViewsError::new("ValueError", e.to_string()))
    };
    match v {
        PyValue::Str(s) if is_any_id(s) => try_number(s)
            .map(i64::from)
            .map_err(|e| ViewsError::new("ValueError", e.to_string())),
        PyValue::Str(s) => {
            let c: Vec<char> = s.chars().collect();
            let d: String = c[c.len().saturating_sub(4)..].iter().collect();
            if s.starts_with("MR") {
                b34(&d)
            } else if s.starts_with('B')
                || d.chars()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
            {
                int16_tail(s).map_err(|m| ViewsError::new("ValueError", m))
            } else {
                Ok(i64::from(grammar::SPACE) + b34(&d)?)
            }
        }
        PyValue::List(_) => Err(ViewsError::new(
            "TypeError",
            "int() can't convert non-string with explicit base",
        )),
        // See #12299: a dict id (KeyError on a slice) is not modelled.
        other => Err(ViewsError::new(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(other)),
        )),
    }
}

/// `r["path"]` as `os.path` needs it.
fn path_of(r: &PyValue) -> Result<&str, ViewsError> {
    match item(r, "path")? {
        PyValue::Str(s) => Ok(s),
        other => Err(ViewsError::new(
            "TypeError",
            format!(
                "expected str, bytes or os.PathLike object, not {}",
                type_name(other)
            ),
        )),
    }
}

/// `d[key] = v`: in place when the key exists, else appended.
pub(crate) fn set(d: &mut PyValue, key: &str, v: PyValue) {
    if let PyValue::Dict(pairs) = d {
        match pairs.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = v,
            None => pairs.push((key.to_owned(), v)),
        }
    }
}

/// `key in d` for a dict.
fn has_key(d: &PyValue, key: &str) -> bool {
    matches!(d, PyValue::Dict(p) if p.iter().any(|(k, _)| k == key))
}

/// `list(v)` for the values a `replaces` field can hold.
fn as_list(v: &PyValue) -> Result<Vec<PyValue>, ViewsError> {
    match v {
        PyValue::List(l) => Ok(l.clone()),
        PyValue::Str(s) => Ok(s.chars().map(|c| PyValue::Str(c.to_string())).collect()),
        PyValue::Dict(p) => Ok(p.iter().map(|(k, _)| PyValue::Str(k.clone())).collect()),
        other => Err(ViewsError::new(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// `_ids(value)`: brief ids in a registry `replaces` value.
fn registry_ids(v: Option<&PyValue>) -> Result<Vec<String>, ViewsError> {
    let items = match v {
        Some(PyValue::Str(s)) => vec![PyValue::Str(s.clone())],
        Some(x) if truthy(x) => as_list(x)?,
        _ => Vec::new(),
    };
    Ok(items
        .iter()
        .filter_map(|x| match x {
            PyValue::Str(s) => Some(ids(s)),
            _ => None,
        })
        .flatten()
        .collect())
}

/// Why: a brief written for the owner, and a brief another brief replaces,
/// change which list it shows in.
/// What: `mark_for_owner_and_replaced(rows, registry_rows)` in place:
/// `for_owner` on every row (a header mark, a dated morning-brief name, or
/// `for_owner: true` on its registry line), `replaces` (header ids then the
/// registry line's, first occurrence kept), then, newest row first by
/// `(mtime, path)`, `replaced_by {id, project, path, title}` on each brief
/// a newer brief replaces, skipping an edge that would close a cycle.
/// Test: `briefs_matches_python_goldens` (`mark-*` cases).
///
/// # Errors
/// What the Python lets escape: a non-dict row, a missing key, an id
/// `int(..., 16)` cannot read, mtimes that cannot be compared.
pub(crate) fn mark_for_owner_and_replaced(
    rows: &mut [PyValue],
    registry: &[PyValue],
) -> Result<(), ViewsError> {
    let mut reg: HashMap<i64, usize> = HashMap::new();
    for (i, r) in registry.iter().enumerate() {
        if let Some(PyValue::Str(id)) = get_attr(r, "id")?
            && crate::writers::brief_ids::id_like(id, false)
        {
            reg.insert(number(&PyValue::Str(id.clone()))?, i);
        }
    }
    let mut by_num: HashMap<i64, usize> = HashMap::new();
    for (i, r) in rows.iter().enumerate() {
        if let Some(b) = get_attr(r, "brief_id")?.filter(|b| truthy(b)) {
            by_num.insert(number(b)?, i);
        }
    }
    for r in rows.iter_mut() {
        let line = match get_attr(r, "brief_id")?.filter(|b| truthy(b)) {
            Some(b) => reg.get(&number(b)?).map(|i| &registry[*i]),
            None => None,
        };
        let owner = get_attr(r, "for_owner")?.is_some_and(truthy)
            || morning(basename(path_of(r)?))
            || line.is_some_and(|l| {
                matches!(crate::pyval::get(l, "for_owner"), Some(PyValue::Bool(true)))
            });
        let mut merged = match get_attr(r, "replaces")?.filter(|v| truthy(v)) {
            Some(v) => as_list(v)?,
            None => Vec::new(),
        };
        merged.extend(
            registry_ids(line.and_then(|l| crate::pyval::get(l, "replaces")))?
                .into_iter()
                .map(PyValue::Str),
        );
        let mut seen: Vec<PyValue> = Vec::new();
        for v in merged {
            if !seen
                .iter()
                .any(|s| crate::dashboard::pyderive::py_eq(Some(s), Some(&v)))
            {
                seen.push(v);
            }
        }
        set(r, "for_owner", PyValue::Bool(owner));
        set(r, "replaces", PyValue::List(seen));
    }
    for i in newest_first(rows)? {
        let r = rows[i].clone();
        let nums = match item(&r, "replaces")? {
            PyValue::List(l) => l.iter().map(number).collect::<Result<Vec<_>, _>>()?,
            other => as_list(other)?
                .iter()
                .map(number)
                .collect::<Result<Vec<_>, _>>()?,
        };
        for n in nums {
            let Some(&old) = by_num.get(&n) else { continue };
            if old == i
                || !get_attr(&r, "brief_id")?.is_some_and(truthy)
                || has_key(&rows[old], "replaced_by")
            {
                continue;
            }
            let (mut x, mut hops) = (Some(i), 0);
            while let Some(xi) = x.filter(|xi| has_key(&rows[*xi], "replaced_by") && hops < 100) {
                let id = item(item(&rows[xi], "replaced_by")?, "id")?;
                x = by_num.get(&number(id)?).copied();
                hops += 1;
                if x == Some(old) {
                    break;
                }
            }
            if x != Some(old) {
                let by = dict(vec![
                    ("id", item(&r, "brief_id")?.clone()),
                    ("project", item(&r, "project")?.clone()),
                    ("path", item(&r, "path")?.clone()),
                    ("title", item(&r, "title")?.clone()),
                ]);
                set(&mut rows[old], "replaced_by", by);
            }
        }
    }
    Ok(())
}

/// Row indices by `(mtime, path)` descending, ties in list order (`sorted(..., reverse=True)`).
fn newest_first(rows: &[PyValue]) -> Result<Vec<usize>, ViewsError> {
    let mut keys = Vec::with_capacity(rows.len());
    for r in rows {
        keys.push((item(r, "mtime")?.clone(), item(r, "path")?.clone()));
    }
    let mut order: Vec<usize> = (0..rows.len()).collect();
    let mut fail = None;
    order.sort_by(|&a, &b| {
        let (ka, kb) = (&keys[a], &keys[b]);
        let res = if crate::dashboard::pyderive::py_eq(Some(&ka.0), Some(&kb.0)) {
            super::py_cmp(&kb.1, &ka.1)
        } else {
            super::py_cmp(&kb.0, &ka.0)
        };
        res.unwrap_or_else(|e| {
            fail.get_or_insert(e);
            std::cmp::Ordering::Equal
        })
    });
    // See #12299: which pair a failed comparison names may differ from Python's.
    fail.map_or(Ok(order), Err)
}

/// `item_refs(datas)`: brief numbers and path tails named in the documents.
fn item_refs(datas: &[PyValue]) -> (HashSet<i64>, HashSet<String>) {
    let (mut nums, mut tails) = (HashSet::new(), HashSet::new());
    for d in datas {
        let s = crate::pyval::dumps(d, None, false);
        // #12294: every `ID_RE` token is an id, so `try_number` always reads it.
        nums.extend(
            ids(&s)
                .iter()
                .filter_map(|m| try_number(m).ok().map(i64::from)),
        );
        tails.extend(
            brief_paths(&s)
                .into_iter()
                .map(|t| t.trim_end_matches(['.', ':']).to_owned()),
        );
    }
    (nums, tails)
}

/// `is_linked(row, nums, tails)`.
fn is_linked(
    r: &PyValue,
    nums: &HashSet<i64>,
    tails: &HashSet<String>,
) -> Result<bool, ViewsError> {
    if let Some(b) = get_attr(r, "brief_id")?.filter(|b| truthy(b))
        && nums.contains(&number(b)?)
    {
        return Ok(true);
    }
    let p = match item(r, "path")? {
        PyValue::Str(s) => s.as_str(),
        other => {
            return Err(ViewsError::new(
                "TypeError",
                format!(
                    "argument of type '{}' is not a container or iterable",
                    type_name(other)
                ),
            ));
        }
    };
    let tail = p
        .split_once("briefs/")
        .map_or_else(|| basename(p), |(_, t)| t);
    Ok(tails.contains(tail))
}

/// Why: For you is the short list the owner reads first.
/// What: `mark_for_you(rows, open_item_datas, pinned)` in place:
/// `for_you_why` is `pinned` (the row's `(project, path)` is pinned),
/// `owner` (`for_owner`), `item` (an open item names its id or its path
/// after `briefs/`) or `""`; `for_you` is that reason with no
/// `replaced_by`.
/// Test: `briefs_matches_python_goldens` (`mark-for-you*` cases).
///
/// # Errors
/// A missing `project`, `path` or `for_owner`, or an unreadable id.
pub(crate) fn mark_for_you(
    rows: &mut [PyValue],
    items: &[PyValue],
    pinned: &[(PyValue, PyValue)],
) -> Result<(), ViewsError> {
    use crate::dashboard::pyderive::py_eq;
    let (nums, tails) = item_refs(items);
    for r in rows.iter_mut() {
        let key = (item(r, "project")?, item(r, "path")?);
        let pin = pinned
            .iter()
            .any(|(p, q)| py_eq(Some(p), Some(key.0)) && py_eq(Some(q), Some(key.1)));
        let why = if pin {
            "pinned"
        } else if truthy(item(r, "for_owner")?) {
            "owner"
        } else if is_linked(r, &nums, &tails)? {
            "item"
        } else {
            ""
        };
        let for_you = !why.is_empty() && !has_key(r, "replaced_by");
        set(r, "for_you", PyValue::Bool(for_you));
        set(r, "for_you_why", text(why));
    }
    Ok(())
}

/// Why: a moved brief keeps its old path, so the reader looks in the
/// archive after the checkout (`project_roots`).
/// What: `[]` for an unknown project; the checkout alone unless `rel`
/// starts `local/briefs`; then also `<archive_root>/<project>` when it is a
/// directory.
/// Test: `briefs_matches_python_goldens` (`roots` case).
pub fn project_roots(
    projects: &[(String, String)],
    project: &str,
    rel: &[String],
    archive_root: &str,
) -> Vec<String> {
    let Some(live) = projects
        .iter()
        .find(|(k, _)| k == project)
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
    else {
        return Vec::new();
    };
    if rel.len() < 2 || rel[0] != "local" || rel[1] != "briefs" {
        return vec![live];
    }
    let arch = join(archive_root, project);
    let mut out = vec![live];
    if isdir(&arch) {
        out.push(arch);
    }
    out
}

/// One archived brief: project, path segments under the project, real path.
pub type Archived = (String, Vec<String>, String);

/// Why: `/briefs` lists moved briefs under their old path (`archived_files`).
/// What: every regular, non-symlink `.md` file under
/// `<archive_root>/<project>/local/briefs`, walked as `os.walk` does (entry
/// order of the directory, a directory's files before its subdirectories,
/// dot directories and symlinked directories not entered, unreadable
/// directories skipped).
/// Test: `briefs_matches_python_goldens` (`archived` case).
pub fn archived_files(projects: &[(String, String)], archive_root: &str) -> Vec<Archived> {
    let mut out = Vec::new();
    for (project, _) in projects {
        let top = join_all(archive_root, &[project, "local", "briefs"]);
        walk(&top, &["local".into(), "briefs".into()], project, &mut out);
    }
    out
}

fn walk(top: &str, segs: &[String], project: &str, out: &mut Vec<Archived>) {
    let Ok(list) = std::fs::read_dir(top) else {
        return;
    };
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    for entry in list.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let is_dir = std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir());
        if is_dir {
            dirs.push(name)
        } else {
            files.push(name)
        }
    }
    for n in files {
        let p = join(top, &n);
        let regular = std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_file());
        if n.ends_with(".md") && regular {
            let mut rel = segs.to_vec();
            rel.push(n);
            out.push((project.to_owned(), rel, p));
        }
    }
    for d in dirs.into_iter().filter(|d| !d.starts_with('.')) {
        let p = join(top, &d);
        if std::fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink()) {
            let mut rel = segs.to_vec();
            rel.push(d);
            walk(&p, &rel, project, out);
        }
    }
}

/// A JSON argument as Python values.
pub(crate) fn load_arg(json: &str) -> Result<PyValue, ViewsError> {
    crate::pyjson_load::loads(json).map_err(|e| ViewsError::new("JSONDecodeError", e.py_str()))
}

/// A JSON list argument.
pub(crate) fn load_list(json: &str) -> Result<Vec<PyValue>, ViewsError> {
    match load_arg(json)? {
        PyValue::List(l) => Ok(l),
        other => Err(ViewsError::new(
            "TypeError",
            format!("expected a list, got {}", type_name(&other)),
        )),
    }
}

/// `parse_brief(real)` as `json.dumps` text, uncached.
///
/// # Errors
/// The `OSError` the Python raises.
pub fn parse_brief_json(real: &str) -> Result<String, ViewsError> {
    parse_brief(real, None).map(|v| dumps(&v))
}

/// Why: the `/briefs` flags, from JSON as the server holds the rows.
/// What: `mark_for_owner_and_replaced(rows, read_registry(registry))`, then
/// `mark_for_you(rows, items, pinned)` when `items` is given (`pinned` a
/// JSON list of `[project, path]`); the rows' `json.dumps` text.
/// Test: `briefs_matches_python_goldens` (`mark-*` cases).
///
/// # Errors
/// An unreadable registry, or what either step lets escape.
pub fn mark_briefs(
    rows: &str,
    registry: &str,
    for_you: Option<(&str, &str)>,
) -> Result<String, ViewsError> {
    let mut rows = load_list(rows)?;
    let reg = crate::writers::brief_ids::read_registry(std::path::Path::new(registry))
        .map_err(|l| last_line(&l))?;
    mark_for_owner_and_replaced(&mut rows, &reg)?;
    if let Some((items, pinned)) = for_you {
        let items = load_list(items)?;
        let pins: Vec<(PyValue, PyValue)> = load_list(pinned)?
            .into_iter()
            .filter_map(|p| match p {
                PyValue::List(mut l) if l.len() == 2 => {
                    let b = l.pop()?;
                    Some((l.pop()?, b))
                }
                _ => None,
            })
            .collect();
        mark_for_you(&mut rows, &items, &pins)?;
    }
    Ok(dumps(&PyValue::List(rows)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cache_keeps_an_answer_until_mtime_or_size_change() {
        let t = tempfile::tempdir().expect("tempdir");
        let p = t.path().join("b.md");
        let ps = p.to_string_lossy().into_owned();
        std::fs::write(&p, "# One\n").expect("write");
        let cache = ParseCache::default();
        let first = parse_brief(&ps, Some(&cache)).expect("parse");
        let mtime = std::fs::metadata(&p)
            .expect("stat")
            .modified()
            .expect("mtime");
        std::fs::write(&p, "# Two\n").expect("rewrite");
        let f = std::fs::File::options().write(true).open(&p).expect("open");
        f.set_modified(mtime).expect("touch");
        assert_eq!(parse_brief(&ps, Some(&cache)).expect("cached"), first);
        std::fs::write(&p, "# Three\n").expect("grow");
        let fresh = parse_brief(&ps, Some(&cache)).expect("fresh");
        assert_eq!(crate::pyval::get(&fresh, "title"), Some(&text("Three")));
    }
}
