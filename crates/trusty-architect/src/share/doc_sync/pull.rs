//! `doc_sync.pull`: the 3-way pull, its patch, its report, and the Doc's open comments.
//!
//! Why: the pull file is what the Architect reviews before `--apply`; its
//! text and the patch must match the script's so either can be read the
//! same way during the cutover.
//! What: [`DocSync::pull`] runs [`three_way`] and [`apply_hunks`], anchors
//! each open comment ([`open_comments`], [`anchor_comment`]) on the master,
//! writes `pulls/<id>-<stamp>.diff` (a `unified_diff` of the master against
//! the master with clean hunks) and `pulls/<id>-<stamp>.md`
//! ([`render_pull`]), and with `--apply` writes the merged master (to the
//! sink in shadow mode).
//! Test: `share_doc_sync_matches_python_goldens` (the `pull-*` and
//! `comments-*` cases), `doc_sync_apply_with_a_sink_leaves_the_master`.

use super::merge::{Hunk, Status, apply_hunks, three_way};
use super::{DocSync, DocSyncError, dict, join, makedirs, need, raised, read, s, write};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::{get, py_str, truthy, type_name};
use crate::share::ShareJson;
use crate::share::difflib::{Matcher, splitlines_keepends, unified_diff};
use crate::share::normalise::{blocks, normalise_line};

type Res<T> = Result<T, DocSyncError>;

/// One open comment (the script's plain dict).
#[derive(Debug, Clone, PartialEq)]
pub struct Comment {
    id: PyValue,
    author: PyValue,
    text: PyValue,
    quote: PyValue,
    /// The master line the quote anchors to.
    pub line: Option<usize>,
}

/// `a or b`.
fn or(a: Option<&PyValue>, b: PyValue) -> PyValue {
    a.filter(|v| truthy(v)).cloned().unwrap_or(b)
}

/// `len(v)` for a list, dict or string; anything else is a `TypeError`.
fn py_len(v: &PyValue) -> Res<usize> {
    match v {
        PyValue::List(l) => Ok(l.len()),
        PyValue::Dict(d) => Ok(d.len()),
        PyValue::Str(t) => Ok(t.chars().count()),
        other => Err(raised(
            "TypeError",
            format!("object of type '{}' has no len()", type_name(other)),
        )),
    }
}

fn attr_error(v: &PyValue, attr: &str) -> DocSyncError {
    raised(
        "AttributeError",
        format!("'{}' object has no attribute '{attr}'", type_name(v)),
    )
}

/// `open_comments(raw)`: unresolved, undeleted comments of a Drive export.
///
/// # Errors
/// A non-dict item, or a `replies` value with no length, as the script raises.
pub(crate) fn open_comments(raw: &PyValue) -> Res<Vec<Comment>> {
    let empty = PyValue::List(Vec::new());
    let items = match raw {
        PyValue::Dict(_) => get(raw, "comments")
            .or_else(|| get(raw, "items"))
            .unwrap_or(&empty),
        other => other,
    };
    let items: Vec<PyValue> = match items {
        PyValue::List(l) => l.clone(),
        PyValue::Dict(d) => d.iter().map(|(k, _)| s(k)).collect(),
        PyValue::Str(t) => t.chars().map(|c| s(&c.to_string())).collect(),
        other => {
            return Err(raised(
                "TypeError",
                format!("'{}' object is not iterable", type_name(other)),
            ));
        }
    };
    let mut out = Vec::new();
    for c in &items {
        if !matches!(c, PyValue::Dict(_)) {
            return Err(attr_error(c, "get"));
        }
        let status = get(c, "status").map_or_else(String::new, py_str);
        if get(c, "resolved").is_some_and(truthy)
            || get(c, "deleted").is_some_and(truthy)
            || status.to_lowercase() == "resolved"
        {
            continue;
        }
        let q = or(get(c, "quotedFileContent"), PyValue::Dict(Vec::new()));
        let quote = match &q {
            PyValue::Dict(_) => get(&q, "value").cloned().unwrap_or(PyValue::Null),
            other => other.clone(),
        };
        let quote = if truthy(&quote) {
            quote
        } else {
            or(get(c, "quoted"), or(get(c, "anchor_text"), s("")))
        };
        let author = get(c, "author").cloned().unwrap_or(PyValue::Null);
        let author = match &author {
            PyValue::Dict(_) => get(&author, "displayName").cloned().unwrap_or(s("")),
            other => or(Some(other), s("")),
        };
        let id = or(get(c, "id"), get(c, "commentId").cloned().unwrap_or(s("")));
        let text = or(get(c, "content"), get(c, "text").cloned().unwrap_or(s("")));
        let replies = or(get(c, "replies"), PyValue::List(Vec::new()));
        py_len(&replies)?;
        out.push(Comment {
            id,
            author,
            text,
            quote,
            line: None,
        });
    }
    Ok(out)
}

/// `anchor_comment(c, master)`: the master line holding the quote, exactly or
/// by the best `SequenceMatcher` ratio of at least 0.6.
///
/// # Errors
/// A quote that is not a string, as `normalise_line` raises on it.
pub fn anchor_comment(c: &Comment, master: &str) -> Res<Option<usize>> {
    if !truthy(&c.quote) {
        return Ok(None);
    }
    let PyValue::Str(quote) = &c.quote else {
        return Err(attr_error(&c.quote, "rstrip"));
    };
    let q: Vec<char> = normalise_line(quote).chars().collect();
    if q.is_empty() {
        return Ok(None);
    }
    let qs: String = q.iter().collect();
    let (mut best, mut best_r) = (None, 0.0_f64);
    for b in blocks(master) {
        if b.norm.contains(&qs) {
            return Ok(Some(b.lineno));
        }
        let norm: Vec<char> = b.norm.chars().collect();
        let r = Matcher::new(&q, &norm, true).ratio();
        if r > best_r {
            (best, best_r) = (Some(b.lineno), r);
        }
    }
    Ok(if best_r >= 0.6 { best } else { None })
}

fn int(n: usize) -> PyValue {
    PyValue::Int(PyInt::Small(i64::try_from(n).unwrap_or(i64::MAX)))
}

fn count(hunks: &[Hunk], st: Status) -> usize {
    hunks.iter().filter(|h| h.status == st).count()
}

fn opt_line(n: Option<usize>) -> String {
    n.map_or_else(|| "None".to_owned(), |n| n.to_string())
}

/// `render_pull(...)`: the pull file's text.
fn render_pull(
    doc_id: &str,
    e: &PyValue,
    hunks: &[Hunk],
    cs: &[Comment],
    diff_path: &str,
    applied: bool,
) -> Res<String> {
    let f = |k: &str| need(e, k).map(py_str);
    let lp = need(e, "last_publish")?;
    let (clean, conflict, already) = (
        count(hunks, Status::Clean),
        count(hunks, Status::Conflict),
        count(hunks, Status::Already),
    );
    let mut l = vec![
        format!("# Pull {doc_id}: {}", f("title")?),
        String::new(),
        format!(
            "Master `{}`; Doc `{}`; base = Doc at Drive v{} ({}).",
            f("master")?,
            f("gdoc_id")?,
            py_str(need(lp, "drive_version")?),
            py_str(need(lp, "at")?)
        ),
        format!(
            "Doc-side hunks: {} ({clean} clean, {conflict} conflict, {already} already in master). \
             Applied to master: {}.",
            hunks.len(),
            if applied {
                "yes (clean only)"
            } else {
                "no (dry run; use --apply)"
            }
        ),
        format!("Patch of clean hunks: `{diff_path}`."),
        String::new(),
        "## Doc-side changes".into(),
        String::new(),
    ];
    if hunks.is_empty() {
        l.push("None.".into());
    }
    for (k, h) in hunks.iter().enumerate() {
        let reason = if h.reason.is_empty() {
            String::new()
        } else {
            format!(" - {}", h.reason)
        };
        l.push(format!(
            "### {}. {} [{}] master line {}{reason}",
            k + 1,
            h.kind,
            h.status.as_str(),
            opt_line(h.loc)
        ));
        l.extend(h.base.iter().map(|b| format!("- was: {b}")));
        l.extend(h.theirs.iter().map(|t| format!("+ now: {}", t.norm)));
        l.push(String::new());
    }
    l.extend(["## Open comments".to_owned(), String::new()]);
    if cs.is_empty() {
        l.push("None.".into());
    }
    for c in cs {
        let at = match c.line {
            Some(n) if n > 0 => format!("master line {n}"),
            _ => "no anchor found in master".to_owned(),
        };
        l.push(format!(
            "- {} {} ({at}): {}",
            py_str(&c.id),
            py_str(&c.author),
            py_str(&c.text)
        ));
        if truthy(&c.quote) {
            l.push(format!("  quoted: {}", py_str(&c.quote)));
        }
    }
    Ok(l.join("\n") + "\n")
}

impl DocSync<'_> {
    /// `pull(doc_id, export, comments, apply)`: writes the pull and diff files.
    ///
    /// # Errors
    /// `Exit` for an unknown or never-published id; a missing file as raised.
    pub fn pull(
        &self,
        doc_id: &str,
        export: &str,
        comments: Option<&str>,
        apply: bool,
    ) -> Res<ShareJson> {
        let reg = self.load_registry()?;
        let e = super::entry(&reg, doc_id)?;
        if !get(e, "last_publish").is_some_and(truthy) {
            return Err(DocSyncError::Exit(
                "doc_sync: never published; record-publish a baseline before pull".into(),
            ));
        }
        let master_abs = self.resolve(super::path_of(need(e, "master")?)?);
        let ours = read(&master_abs)?;
        let theirs = read(export)?;
        let base = self.base_text(e)?.unwrap_or_default();
        let mut hunks = three_way(&base, &theirs, &ours);
        let (new_text, applied) = apply_hunks(&ours, &mut hunks)?;
        let mut cs = Vec::new();
        if let Some(path) = comments.filter(|c| !c.is_empty()) {
            let raw = loads(&read(path)?).map_err(|e| raised("JSONDecodeError", e.py_str()))?;
            cs = open_comments(&raw)?;
            for c in &mut cs {
                c.line = anchor_comment(c, &ours)?;
            }
        }
        let diff = unified_diff(
            &splitlines_keepends(&ours),
            &splitlines_keepends(&new_text),
            "master",
            "master+clean-hunks",
        );
        let stamp = (self.now)().replace(['-', ':'], "");
        let pdir = join(&self.data_dir, "pulls");
        makedirs(&pdir)?;
        let base_path = join(&pdir, &format!("{doc_id}-{stamp}"));
        let diff_file = format!("{base_path}.diff");
        let pull_file = format!("{base_path}.md");
        write(&diff_file, &diff)?;
        write(
            &pull_file,
            &render_pull(doc_id, e, &hunks, &cs, &diff_file, apply)?,
        )?;
        if apply && applied > 0 {
            match &self.master_sink {
                Some(sink) => {
                    makedirs(sink)?;
                    write(&join(sink, &format!("{doc_id}.md")), &new_text)?;
                }
                None => write(&master_abs, &new_text)?,
            }
        }
        let counts = dict(vec![
            ("clean", int(count(&hunks, Status::Clean))),
            ("conflict", int(count(&hunks, Status::Conflict))),
            ("already", int(count(&hunks, Status::Already))),
        ]);
        Ok(ShareJson(dict(vec![
            ("pull_file", s(&pull_file)),
            ("diff_file", s(&diff_file)),
            ("counts", counts),
            ("applied", int(if apply { applied } else { 0 })),
            ("comments", int(cs.len())),
        ])))
    }
}
