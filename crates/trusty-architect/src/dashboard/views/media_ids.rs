//! `dashboard_media.py`, the write side: stable media ids and the archive.
//!
//! Why: each diagram, image, `.json` file and brief keeps one id, `B` plus
//! four hex digits, in the store collection `media`, and the owner can move
//! a file out of the list without deleting it.
//! What: [`MediaStore`] wraps the prototype store port; `backfill_ids`
//! renames legacy two-digit ids, `sync_ids` gives every listed file a
//! document (first free number after the highest, brief registry numbers
//! reserved), marks vanished files done and reopens returning ones, retrying
//! a `Conflict` up to 12 times; [`archive_media`] moves a file into
//! `<media root>/archive/` and deletes its document, moving the file back if
//! the delete fails. All three hold one process-wide lock (`_ID_LOCK`).
//! Test: `media_ids_matches_python_goldens` (tests/views_parity.rs).
// #12299: W4b slice 4.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::brief_scan::{lower, splitext_ext};
use super::briefs::{last_line, os_err};
use super::media::{ARCHIVE_DIR, Denied, media_roots, resolve_media, root_of};
use super::{ViewsError, dict, dumps, text};
use crate::Clock;
use crate::dashboard::store::py::{Options, PyDocOut, PyStore, PyStoreError};
use crate::lifecycle::pyos::{basename, dirname, exists, join, join_all, realpath};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy};

/// The number of possible media ids (`B0000`..`Bffff`).
const MEDIA_SPACE: u32 = 1 << 16;
/// Plans a sync or backfill re-reads after a `Conflict`.
const ATTEMPTS: usize = 12;
/// `_ID_LOCK`.
static ID_LOCK: Mutex<()> = Mutex::new(());

fn id_lock() -> std::sync::MutexGuard<'static, ()> {
    ID_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A store exception as the Python raises it.
fn store_err(e: &PyStoreError) -> ViewsError {
    ViewsError::new(e.class(), e.to_string())
}

/// The dashboard store the media ids live in.
pub struct MediaStore {
    inner: PyStore,
    /// Skip malformed registry lines (the served routes, #12717 ruling)
    /// rather than raise as the script does.
    skip_bad_registry: bool,
}

impl MediaStore {
    /// Why: the views take the store as a parameter, never a default root.
    /// What: `Store(root, fmt, actor, schema_mode="off", clock)` over the
    /// prototype store port; `root` must be absolute.
    /// Test: `media_ids_matches_python_goldens`.
    ///
    /// # Errors
    /// `StoreError` for a format other than `dir` or `jsonl`.
    pub fn open(
        root: &str,
        fmt: &str,
        actor: &str,
        clock: Arc<dyn Clock + Send + Sync>,
    ) -> Result<Self, ViewsError> {
        let opts = Options {
            fmt: Some(fmt.to_owned()),
            actor: Some(actor.to_owned()),
            schema_mode: Some("off".to_owned()),
            prune_log: None,
        };
        PyStore::new(root, opts, &|_| None, Path::new("/"), PathBuf::new(), clock)
            .map(|inner| Self {
                inner,
                skip_bad_registry: false,
            })
            .map_err(|e| store_err(&e))
    }

    /// The media ids over the server's own open store; a malformed
    /// registry line is skipped there (#12717 ruling).
    /// Test: `brief_rows_skip_malformed_registry_lines`.
    // #12717: PR3a-2, `/media` and `/briefs` sync ids in the server's store.
    pub(crate) fn over(inner: PyStore) -> Self {
        Self {
            inner,
            skip_bad_registry: true,
        }
    }

    /// `list_docs("media")`.
    pub(crate) fn media_docs(&self) -> Result<Vec<PyDocOut>, ViewsError> {
        self.inner
            .list_docs(&text("media"), None, None, false, None)
            .map_err(|e| store_err(&e))
    }

    /// Why: the parity test compares the documents a sync leaves behind.
    /// What: `[{id, version, data}]` of the `media` collection as JSON.
    /// Test: `media_ids_matches_python_goldens`.
    ///
    /// # Errors
    /// The store's read error.
    pub fn media_docs_json(&self) -> Result<String, ViewsError> {
        let docs = self.media_docs()?;
        let rows = docs
            .into_iter()
            .map(|d| {
                dict(vec![
                    ("id", text(d.id)),
                    ("version", PyValue::Int(d.version)),
                    ("data", d.data),
                ])
            })
            .collect();
        Ok(dumps(&PyValue::List(rows)))
    }

    /// `_registry(store)`: `local/briefs/registry.jsonl` beside the store.
    fn registry(&self) -> String {
        join_all(&dirname(&self.inner.root), &["briefs", "registry.jsonl"])
    }
}

/// A `(project, path)` pair as a dict key; a list or dict is unhashable.
pub(crate) fn key_of(project: &PyValue, path: &PyValue) -> Result<String, ViewsError> {
    for v in [project, path] {
        if let PyValue::List(_) | PyValue::Dict(_) = v {
            return Err(ViewsError::new(
                "TypeError",
                format!("unhashable type: '{}'", crate::pyval::type_name(v)),
            ));
        }
    }
    // See #12299: keys equal across int, float and bool are told apart.
    Ok(dumps(&PyValue::List(vec![project.clone(), path.clone()])))
}

/// `int(id[1:], 16)` of an id that passed a media id pattern.
fn hex_tail(id: &str) -> u32 {
    u32::from_str_radix(crate::pystr::strip(id.get(1..).unwrap_or("")), 16).unwrap_or(0)
}

/// `^B[0-9a-f]{n}$`, with `$` also before one final newline.
fn media_id_like(id: &str, n: usize) -> bool {
    let id = id.strip_suffix('\n').unwrap_or(id);
    id.strip_prefix('B').is_some_and(|h| {
        h.len() == n
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// `_used(docs, registry)`: live media numbers plus the brief registry's;
/// with `skip_bad`, only the rows `read_registry_usable` keeps (#12717).
fn used(docs: &[PyDocOut], registry: &str, skip_bad: bool) -> Result<HashSet<u32>, ViewsError> {
    use crate::writers::brief_ids::{id_like, id_str, number, read_registry, read_registry_usable};
    let mut got: HashSet<u32> = docs
        .iter()
        .filter(|d| media_id_like(&d.id, 4))
        .map(|d| hex_tail(&d.id))
        .collect();
    let rows = if skip_bad {
        read_registry_usable(Path::new(registry))
    } else {
        read_registry(Path::new(registry))
    };
    for r in rows.map_err(|l| last_line(&l))? {
        let id = id_str(&r).map_err(|l| last_line(&l))?;
        if id_like(id, false) {
            // #12294: `number` reads base-34 ids and fails on a bad one.
            got.insert(number(id).map_err(|l| last_line(&l))?);
        }
    }
    Ok(got)
}

/// `_alloc(used)`: the first free id after the highest used, wrapping.
fn alloc(used: &HashSet<u32>) -> Option<String> {
    let top = used.iter().max().map_or(-1, |m| i64::from(*m));
    (1..=i64::from(MEDIA_SPACE))
        .map(|k| u32::try_from((top + k).rem_euclid(i64::from(MEDIA_SPACE))).unwrap_or(0))
        .find(|c| !used.contains(c))
        .map(|c| format!("B{c:04x}"))
}

/// One `media` op.
fn op(kind: &str, id: &str, if_version: PyValue, data: Option<PyValue>) -> PyValue {
    let mut pairs = vec![
        ("op", text(kind)),
        ("collection", text("media")),
        ("id", text(id)),
        ("if_version", if_version),
    ];
    if let Some(d) = data {
        pairs.push(("data", d));
    }
    dict(pairs)
}

/// `dict(d, **changes)`: keys kept in place, new ones appended.
fn with(data: &PyValue, drop: Option<&str>, changes: &[(&str, &str)]) -> PyValue {
    let mut out = match data {
        PyValue::Dict(p) => PyValue::Dict(
            p.iter()
                .filter(|(k, _)| Some(k.as_str()) != drop)
                .cloned()
                .collect(),
        ),
        other => other.clone(),
    };
    for (k, v) in changes {
        super::briefs::set(&mut out, k, text(*v));
    }
    out
}

/// `store.batch(ops)`: `Ok(false)` on a `Conflict`.
fn batch(store: &MediaStore, ops: Vec<PyValue>) -> Result<bool, ViewsError> {
    match store.inner.batch(&PyValue::List(ops), None) {
        Ok(_) => Ok(true),
        Err(PyStoreError::Conflict(_)) => Ok(false),
        Err(e) => Err(store_err(&e)),
    }
}

/// Why: ids grew from two to four hex digits; old documents
/// move once (`backfill_ids`).
/// What: each `Bxx` document is rewritten as `B00xx` (or the next free id
/// when that is taken) and the old one deleted in the same batch; the
/// count renamed, 0 once nothing is legacy.
/// Test: `media_ids_matches_python_goldens` (`backfill` case).
fn backfill_ids(store: &MediaStore) -> Result<usize, ViewsError> {
    let _g = id_lock();
    for _ in 0..ATTEMPTS {
        let docs = store.media_docs()?;
        let legacy: Vec<&PyDocOut> = docs.iter().filter(|d| media_id_like(&d.id, 2)).collect();
        if legacy.is_empty() {
            return Ok(0);
        }
        let mut taken = used(&docs, &store.registry(), store.skip_bad_registry)?;
        let mut ops = Vec::new();
        for d in &legacy {
            let want = hex_tail(&d.id);
            let nid = if taken.contains(&want) {
                match alloc(&taken) {
                    Some(n) => n,
                    None => return Ok(0),
                }
            } else {
                format!("B{want:04x}")
            };
            taken.insert(hex_tail(&nid));
            ops.push(op("set", &nid, int0(), Some(d.data.clone())));
            ops.push(op("delete", &d.id, PyValue::Int(d.version.clone()), None));
        }
        if batch(store, ops)? {
            return Ok(legacy.len());
        }
    }
    Err(ViewsError::new(
        "Conflict",
        "media ids: backfill could not settle after 12 attempts",
    ))
}

fn int0() -> PyValue {
    PyValue::Int(PyInt::Small(0))
}

/// Why: every listed file needs an id, and an id must not move while its
/// file is away (`sync_ids`).
/// What: after `backfill_ids`, a new document `{project, path, status
/// open, created, updated}` for each unseen key (sorted), `done` with
/// `done_at` for a document whose file is gone, `open` again (without
/// `done_at`) for one that returned; `key_of` to id (`None` only when all
/// 65536 ids are taken).
/// Test: `media_ids_matches_python_goldens`.
///
/// # Errors
/// An unsortable key, an unreadable registry or store, a store refusal, or
/// `Conflict` after 12 attempts.
pub(crate) fn sync_ids(
    store: &MediaStore,
    keys: &[(PyValue, PyValue)],
) -> Result<HashMap<String, Option<String>>, ViewsError> {
    let mut uniq: Vec<(PyValue, PyValue)> = Vec::new();
    let mut seen = HashSet::new();
    for (p, q) in keys {
        if seen.insert(key_of(p, q)?) {
            uniq.push((p.clone(), q.clone()));
        }
    }
    let mut fail = None;
    uniq.sort_by(|a, b| {
        let first = super::py_cmp(&a.0, &b.0);
        let res = match first {
            Ok(std::cmp::Ordering::Equal) => super::py_cmp(&a.1, &b.1),
            other => other,
        };
        res.unwrap_or_else(|e| {
            fail.get_or_insert(e);
            std::cmp::Ordering::Equal
        })
    });
    if let Some(e) = fail {
        return Err(e);
    }
    backfill_ids(store)?;
    let _g = id_lock();
    for _ in 0..ATTEMPTS {
        let docs = store.media_docs()?;
        let mut have: Vec<(String, &PyDocOut)> = Vec::new();
        let mut at: HashMap<String, usize> = HashMap::new();
        for d in &docs {
            let g = |k| get(&d.data, k).cloned().unwrap_or(PyValue::Null);
            let k = key_of(&g("project"), &g("path"))?;
            match at.get(&k) {
                Some(&i) => have[i].1 = d,
                None => {
                    at.insert(k.clone(), have.len());
                    have.push((k, d));
                }
            }
        }
        let now = store.inner.now_iso();
        let mut taken = used(&docs, &store.registry(), store.skip_bad_registry)?;
        let (mut ops, mut new) = (Vec::new(), HashMap::new());
        for (p, q) in &uniq {
            let k = key_of(p, q)?;
            if at.contains_key(&k) {
                continue;
            }
            let Some(nid) = alloc(&taken) else { break };
            taken.insert(hex_tail(&nid));
            let data = dict(vec![
                ("project", p.clone()),
                ("path", q.clone()),
                ("status", text("open")),
                ("created", text(now.as_str())),
                ("updated", text(now.as_str())),
            ]);
            ops.push(op("set", &nid, int0(), Some(data)));
            new.insert(k, nid);
        }
        let present: HashSet<String> = uniq.iter().filter_map(|(p, q)| key_of(p, q).ok()).collect();
        for (k, d) in &have {
            let done = matches!(get(&d.data, "status"), Some(PyValue::Str(s)) if s == "done");
            let version = PyValue::Int(d.version.clone());
            if present.contains(k) && done {
                let data = with(
                    &d.data,
                    Some("done_at"),
                    &[("status", "open"), ("updated", now.as_str())],
                );
                ops.push(op("set", &d.id, version, Some(data)));
            } else if !present.contains(k) && !done {
                let changes = [
                    ("status", "done"),
                    ("done_at", now.as_str()),
                    ("updated", now.as_str()),
                ];
                ops.push(op(
                    "set",
                    &d.id,
                    version,
                    Some(with(&d.data, None, &changes)),
                ));
            }
        }
        if !ops.is_empty() && !batch(store, ops)? {
            continue;
        }
        let mut ids: HashMap<String, Option<String>> = have
            .iter()
            .map(|(k, d)| (k.clone(), Some(d.id.clone())))
            .collect();
        ids.extend(new.into_iter().map(|(k, v)| (k, Some(v))));
        for (p, q) in &uniq {
            ids.entry(key_of(p, q)?).or_insert(None);
        }
        return Ok(ids);
    }
    Err(ViewsError::new(
        "Conflict",
        "media ids: could not settle after 12 attempts",
    ))
}

/// `os.replace(src, dst)` failing: Python names both paths.
fn moved(e: &std::io::Error, src: &str, dst: &str) -> ViewsError {
    let e = os_err(e, src);
    ViewsError::new(
        &e.class,
        format!("{} -> {}", e.message, crate::pystr::py_repr(dst)),
    )
}

/// Why: the owner archives a media item from the pane (`archive_media`,
/// `POST /api/media-archive/<id>`); nothing is deleted from disk.
/// What: the file moves to `<checkout>/<media root>/archive/<name>` (a
/// `-<stamp>` suffix, then `-<stamp>-<n>`, on a clash; `stamp` is
/// `%Y%m%dT%H%M%SZ` now), the `media` document is deleted so the id is free,
/// and the answer is `{id, project, path, archived_to}`. A failed delete
/// moves the file back.
/// Test: `media_ids_matches_python_goldens` (`archive-*` cases).
///
/// # Errors
/// `NotFound` for an unknown id or a file that no longer resolves,
/// `StopIteration` for a path outside the project's media roots that
/// resolves inside them, an `OSError` from the move, a store refusal.
pub fn archive_media(
    store: &MediaStore,
    projects: &[(String, String)],
    media_id: &str,
    denied: Denied<'_>,
    archive_root: &str,
    stamp: &dyn Fn() -> String,
) -> Result<String, ViewsError> {
    let doc = store
        .inner
        .get(&text("media"), &text(media_id))
        .map_err(|e| store_err(&e))?;
    let project = get(&doc.data, "project").cloned().unwrap_or(PyValue::Null);
    let path = get(&doc.data, "path")
        .filter(|v| truthy(v))
        .map_or_else(String::new, py_str);
    let segs: Vec<String> = path.split('/').map(str::to_owned).collect();
    let md = lower(segs.last().map_or("", String::as_str)).ends_with(".md");
    let real = match &project {
        PyValue::Str(p) => resolve_media(projects, p, &segs, denied, md, archive_root),
        _ => None,
    };
    let (Some(real), PyValue::Str(project)) = (real, &project) else {
        return Err(ViewsError::new(
            "NotFound",
            format!("media file for {media_id} not found"),
        ));
    };
    let root_real = realpath(root_of(projects, project).unwrap_or_default());
    let sub = media_roots(project)
        .iter()
        .find(|r| path.starts_with(&format!("{r}/")))
        .ok_or_else(|| ViewsError::new("StopIteration", ""))?;
    let mut parts: Vec<&str> = sub.split('/').collect();
    parts.push(ARCHIVE_DIR);
    let adir = join_all(&root_real, &parts);
    std::fs::create_dir_all(&adir).map_err(|e| os_err(&e, &adir))?;
    let name = basename(&real);
    let mut dest = join(&adir, name);
    if exists(&dest) {
        let ext = splitext_ext(name);
        let stem = &name[..name.len() - ext.len()];
        dest = join(&adir, &format!("{stem}-{}{ext}", stamp()));
        let mut n = 1;
        while exists(&dest) {
            n += 1;
            dest = join(&adir, &format!("{stem}-{}-{n}{ext}", stamp()));
        }
    }
    {
        let _g = id_lock();
        std::fs::rename(&real, &dest).map_err(|e| moved(&e, &real, &dest))?;
        let version = PyValue::Int(doc.version.clone());
        if let Err(e) = store
            .inner
            .delete(&text("media"), &text(media_id), Some(&version), None)
        {
            std::fs::rename(&dest, &real).map_err(|e| moved(&e, &dest, &real))?;
            return Err(store_err(&e));
        }
    }
    let archived_to = dest
        .strip_prefix(&format!("{}/", root_real.trim_end_matches('/')))
        .unwrap_or(&dest)
        .to_owned();
    Ok(dumps(&dict(vec![
        ("id", text(media_id)),
        ("project", text(project.as_str())),
        ("path", text(path)),
        ("archived_to", text(archived_to)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alloc_takes_the_first_free_after_the_highest_and_wraps() {
        assert_eq!(alloc(&HashSet::new()).as_deref(), Some("B0000"));
        assert_eq!(
            alloc(&[3, 7].into_iter().collect()).as_deref(),
            Some("B0008")
        );
        assert_eq!(
            alloc(&[0, 0xffff].into_iter().collect()).as_deref(),
            Some("B0001")
        );
        assert_eq!(alloc(&(0..MEDIA_SPACE).collect()), None);
    }
}
