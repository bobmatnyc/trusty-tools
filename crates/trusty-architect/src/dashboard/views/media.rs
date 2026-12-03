//! `dashboard_media.py`, the read side: the right pane's media library.
//!
//! Why: the pane lists diagrams, images and `.json` files beside the
//! briefs, and `GET /media-file/<project>/<rel>` serves them with the same
//! refusals as `/doc`.
//! What: [`resolve_media`] is the one gate for a served file (extension
//! allow-list, doc roots only, the caller's deny rule on the requested and
//! the resolved path, the real path under the project root, a size cap);
//! `list_media` walks the doc roots for rows `{type, project, path, title,
//! date, size}`; [`media_rows`] and [`brief_rows`] add the stable `B` ids
//! from [`super::media_ids`]. The deny rule, the archive root and the store
//! are parameters.
//! Known gap: a date taken from a file's mtime uses whole seconds (Python
//! rounds the float to microseconds first, which can cross midnight).
//! Test: `media_matches_python_goldens`, `media_ids_matches_python_goldens`
//! (tests/views_parity.rs).
// #12299: W4b slice 4.

use super::brief_scan::{date_prefix, h1, lower, mermaid, splitext_ext};
use super::briefs::{item, os_err, project_roots, read_lossy, set};
use super::media_ids::{MediaStore, key_of, sync_ids};
use super::{ViewsError, dict, dumps, int, text};
use crate::lifecycle::pyos::{join, join_all, realpath};
use crate::pyjson_load::PyValue;
use crate::writers::brief_ids::split_front;

/// Largest servable media file.
pub const MAX_MEDIA: u64 = 10 * 1024 * 1024;
/// Rows a listing returns at most.
pub const MAX_ROWS: usize = 2000;
/// Largest `.md` file read for a mermaid block.
pub const MAX_MD: u64 = 1 << 20;
/// `MEDIA_TYPES`: served extension to content type.
pub const MEDIA_TYPES: [(&str, &str); 7] = [
    (".png", "image/png"),
    (".jpg", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".svg", "image/svg+xml"),
    (".mmd", "text/plain; charset=utf-8"),
    (".mermaid", "text/plain; charset=utf-8"),
    (".json", "application/json; charset=utf-8"),
];
const DIAGRAM_EXT: [&str; 3] = [".mmd", ".mermaid", ".svg"];
const IMAGE_EXT: [&str; 4] = [".png", ".jpg", ".jpeg", ".svg"];
const FILE_EXT: [&str; 1] = [".json"];
const SKIP_DIRS: [&str; 2] = ["node_modules", "target"];
/// `ARCHIVE_DIR`: archived media sit in `<media root>/archive/`.
pub(crate) const ARCHIVE_DIR: &str = "archive";

/// The caller's deny rule: `denied(segments, filename)`.
pub type Denied<'a> = &'a dyn Fn(&[String], &str) -> bool;

/// The content type served for a lower-cased extension.
pub fn media_type(ext: &str) -> Option<&'static str> {
    MEDIA_TYPES.iter().find(|(e, _)| *e == ext).map(|(_, t)| *t)
}

/// `media_roots(project)`: `docs`, plus `local/briefs` for the architect.
pub fn media_roots(project: &str) -> &'static [&'static str] {
    if project == "architect" {
        &["docs", "local/briefs"]
    } else {
        &["docs"]
    }
}

/// `projects.get(project)` with an empty root counted missing.
pub(crate) fn root_of<'a>(projects: &'a [(String, String)], project: &str) -> Option<&'a str> {
    projects
        .iter()
        .find(|(k, _)| k == project)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
}

/// The components of `real` below `root` when `os.path.commonpath` is `root`.
fn below(root: &str, real: &str) -> Option<Vec<String>> {
    let comps = |p: &str| -> Vec<String> {
        p.split('/')
            .filter(|c| !c.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let (r, p) = (comps(root), comps(real));
    (p.len() >= r.len() && p[..r.len()] == r[..]).then(|| p[r.len()..].to_vec())
}

/// Why: every served media file passes one gate (`resolve_media`).
/// What: the real path of `segs` under one of the project's roots (the
/// checkout, then the briefs archive for `local/briefs` paths), or `None`:
/// a bad segment, an extension outside [`MEDIA_TYPES`] (with `md`, not
/// `.md`), a denied requested or resolved path, a resolved path outside the
/// root, not a file, not under a media root, or over the size cap.
/// Test: `media_matches_python_goldens` (`resolve-*` cases).
pub fn resolve_media(
    projects: &[(String, String)],
    project: &str,
    segs: &[String],
    denied: Denied<'_>,
    md: bool,
    archive_root: &str,
) -> Option<String> {
    root_of(projects, project)?;
    let last = segs.last()?;
    if segs
        .iter()
        .any(|s| matches!(s.as_str(), "" | "." | "..") || s.contains(['/', '\\', '\0']))
    {
        return None;
    }
    let ext = lower(splitext_ext(last));
    let bad_ext = if md {
        ext != ".md"
    } else {
        media_type(&ext).is_none()
    };
    if bad_ext || denied(segs, last) {
        return None;
    }
    for root in project_roots(projects, project, segs, archive_root) {
        let root_real = realpath(&root);
        let parts: Vec<&str> = segs.iter().map(String::as_str).collect();
        let real = realpath(&join_all(&root_real, &parts));
        let Some(rsegs) = below(&root_real, &real) else {
            continue;
        };
        if !std::path::Path::new(&real).is_file() {
            continue;
        }
        let rlast = rsegs.last().cloned().unwrap_or_default();
        if denied(&rsegs, &rlast) || lower(splitext_ext(&rlast)) != ext {
            return None;
        }
        let rel = rsegs.join("/");
        if !media_roots(project)
            .iter()
            .any(|r| rel.starts_with(&format!("{r}/")))
        {
            return None;
        }
        let cap = if md { MAX_MD } else { MAX_MEDIA };
        return std::fs::metadata(&real)
            .ok()
            .filter(|m| m.len() <= cap)
            .map(|_| real);
    }
    None
}

/// `_date(name, st)`: the file name's date, else the mtime's UTC day.
fn date_of(name: &str, st: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    date_prefix(name).unwrap_or_else(|| {
        chrono::DateTime::from_timestamp(st.mtime(), 0)
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_default()
    })
}

/// One directory of an `os.walk`: (subdirectory names, file names), in entry order.
fn scan(dir: &str) -> Option<(Vec<String>, Vec<String>)> {
    let list = std::fs::read_dir(dir).ok()?;
    let (mut dirs, mut files) = (Vec::new(), Vec::new());
    for e in list.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if std::fs::metadata(e.path()).is_ok_and(|m| m.is_dir()) {
            dirs.push(name);
        } else {
            files.push(name);
        }
    }
    Some((dirs, files))
}

/// The kinds a file of `ext` lists as under `types`.
fn kinds(ext: &str, types: &[&str]) -> Vec<&'static str> {
    let mut out = Vec::new();
    let want = |t: &str| types.contains(&t);
    if want("diagram") && DIAGRAM_EXT.contains(&ext) {
        out.push("diagram");
    }
    if want("image") && IMAGE_EXT.contains(&ext) {
        out.push("image");
    }
    if want("file") && FILE_EXT.contains(&ext) {
        out.push("file");
    }
    if want("diagram") && ext == ".md" {
        out.push("diagram-md");
    }
    out
}

/// Why: the media library's rows (`list_media`).
/// What: every file of a requested kind under each project's media roots
/// (dot, `node_modules` and `target` directories and the top `archive`
/// folder skipped, symlinked directories not entered) that
/// [`resolve_media`] serves; a `.md` file only with a mermaid block, titled
/// by its H1. Rows newest first by `(date, path, type)`, at most
/// [`MAX_ROWS`]; an SVG lists under both kinds.
/// Test: `media_matches_python_goldens` (`list-*` cases).
///
/// # Errors
/// A served file that cannot be read or stat'ed.
pub(crate) fn list_media(
    projects: &[(String, String)],
    types: &[&str],
    denied: Denied<'_>,
    archive_root: &str,
) -> Result<Vec<PyValue>, ViewsError> {
    let mut out = Vec::new();
    for (project, root) in projects {
        for sub in media_roots(project) {
            let sub_segs: Vec<&str> = sub.split('/').collect();
            let base = join_all(root, &sub_segs);
            let start: Vec<String> = sub_segs.iter().map(|s| (*s).to_owned()).collect();
            let mut stack = vec![(base.clone(), start)];
            while let Some((dir, rel_dir)) = stack.pop() {
                let Some((dirs, files)) = scan(&dir) else {
                    continue;
                };
                for name in files {
                    let ext = lower(splitext_ext(&name));
                    let ks = kinds(&ext, types);
                    if ks.is_empty() {
                        continue;
                    }
                    let mut rel = rel_dir.clone();
                    rel.push(name.clone());
                    let md = ext == ".md";
                    let Some(real) =
                        resolve_media(projects, project, &rel, denied, md, archive_root)
                    else {
                        continue;
                    };
                    let title = if md {
                        let t = read_lossy(&real)?;
                        if !mermaid(&t) {
                            continue;
                        }
                        h1(split_front(&t).1).unwrap_or_else(|| name.clone())
                    } else {
                        name.clone()
                    };
                    let st = std::fs::metadata(&real).map_err(|e| os_err(&e, &real))?;
                    for k in ks {
                        out.push(dict(vec![
                            ("type", text(if k == "diagram-md" { "diagram" } else { k })),
                            ("project", text(project.as_str())),
                            ("path", text(rel.join("/"))),
                            ("title", text(title.as_str())),
                            ("date", text(date_of(&name, &st))),
                            ("size", int(i64::try_from(st.len()).unwrap_or(i64::MAX))),
                        ]));
                    }
                }
                let keep = dirs.into_iter().filter(|d| {
                    !d.starts_with('.')
                        && !SKIP_DIRS.contains(&d.as_str())
                        && !(dir == base && d == ARCHIVE_DIR)
                });
                let mut subdirs: Vec<(String, Vec<String>)> = keep
                    .filter(|d| {
                        std::fs::symlink_metadata(join(&dir, d))
                            .is_ok_and(|m| !m.file_type().is_symlink())
                    })
                    .map(|d| {
                        let mut r = rel_dir.clone();
                        r.push(d.clone());
                        (join(&dir, &d), r)
                    })
                    .collect();
                subdirs.reverse();
                stack.extend(subdirs);
            }
        }
    }
    let key = |r: &PyValue| -> [String; 3] {
        ["date", "path", "type"].map(|k| match crate::pyval::get(r, k) {
            Some(PyValue::Str(s)) => s.clone(),
            _ => String::new(),
        })
    };
    out.sort_by_key(|r| std::cmp::Reverse(key(r)));
    out.truncate(MAX_ROWS);
    Ok(out)
}

/// `(b["project"], b["path"])` for each brief row.
fn brief_keys(briefs: &[PyValue]) -> Result<Vec<(PyValue, PyValue)>, ViewsError> {
    briefs
        .iter()
        .map(|b| Ok((item(b, "project")?.clone(), item(b, "path")?.clone())))
        .collect()
}

/// A media row's `(project, path)`.
fn row_key(r: &PyValue) -> (PyValue, PyValue) {
    let g = |k| crate::pyval::get(r, k).cloned().unwrap_or(PyValue::Null);
    (g("project"), g("path"))
}

/// Why: the `/media` payload (`media_rows`).
/// What: every kind is listed (so the id sync sees the full set), ids are
/// synced with the brief rows' keys joined in, each row gets `id` and, once
/// the viewer opened it, `accessed`; rows of other kinds are dropped. With
/// no store (the session dash) the rows carry no ids.
/// Test: `media_matches_python_goldens`, `media_ids_matches_python_goldens`.
///
/// # Errors
/// What `list_media` or the id sync lets escape.
pub fn media_rows(
    store: Option<&MediaStore>,
    projects: &[(String, String)],
    types: &[&str],
    denied: Denied<'_>,
    briefs_json: &str,
    archive_root: &str,
) -> Result<String, ViewsError> {
    let briefs = super::briefs::load_list(briefs_json)?;
    let mut rows = list_media(
        projects,
        &["diagram", "image", "file"],
        denied,
        archive_root,
    )?;
    if let Some(store) = store {
        let mut keys: Vec<(PyValue, PyValue)> = rows.iter().map(row_key).collect();
        keys.extend(brief_keys(&briefs)?);
        let ids = sync_ids(store, &keys)?;
        let mut seen = std::collections::HashMap::new();
        for d in store.media_docs()? {
            let k = row_key(&d.data);
            seen.insert(
                key_of(&k.0, &k.1)?,
                crate::pyval::get(&d.data, "accessed").cloned(),
            );
        }
        for r in &mut rows {
            let (p, q) = row_key(r);
            let k = key_of(&p, &q)?;
            let id = ids
                .get(&k)
                .cloned()
                .flatten()
                .map_or(PyValue::Null, PyValue::Str);
            set(r, "id", id);
            if let Some(Some(a)) = seen
                .get(&k)
                .filter(|a| a.as_ref().is_some_and(crate::pyval::truthy))
            {
                set(r, "accessed", a.clone());
            }
        }
    }
    rows.retain(|r| matches!(crate::pyval::get(r, "type"), Some(PyValue::Str(t)) if types.contains(&t.as_str())));
    Ok(dumps(&PyValue::List(rows)))
}

/// Why: a brief shows a stable id from the same `media` collection as the
/// diagrams (`brief_rows`).
/// What: with a store, ids are synced over every media file plus the
/// briefs; each brief gets `id` (its durable `brief_id`, else the media
/// id), `media_id` and `pinned` (the media document's `pinned` is `true`).
/// With no store the rows come back unchanged.
/// Test: `media_ids_matches_python_goldens` (`brief-rows-*` cases).
///
/// # Errors
/// A brief row without `project` or `path`, or what the id sync lets escape.
pub fn brief_rows(
    store: Option<&MediaStore>,
    projects: &[(String, String)],
    briefs_json: &str,
    denied: Denied<'_>,
    archive_root: &str,
) -> Result<String, ViewsError> {
    let mut briefs = super::briefs::load_list(briefs_json)?;
    let Some(store) = store else {
        return Ok(dumps(&PyValue::List(briefs)));
    };
    let listed = list_media(
        projects,
        &["diagram", "image", "file"],
        denied,
        archive_root,
    )?;
    let mut keys: Vec<(PyValue, PyValue)> = listed.iter().map(row_key).collect();
    keys.extend(brief_keys(&briefs)?);
    let ids = sync_ids(store, &keys)?;
    let mut docs = std::collections::HashMap::new();
    for d in store.media_docs()? {
        let k = row_key(&d.data);
        docs.insert(key_of(&k.0, &k.1)?, d.data);
    }
    for b in &mut briefs {
        let (p, q) = (item(b, "project")?.clone(), item(b, "path")?.clone());
        let k = key_of(&p, &q)?;
        let media_id = ids
            .get(&k)
            .cloned()
            .flatten()
            .map_or(PyValue::Null, PyValue::Str);
        let id = super::get_attr(b, "brief_id")?
            .filter(|v| crate::pyval::truthy(v))
            .cloned()
            .unwrap_or_else(|| media_id.clone());
        let pinned = docs
            .get(&k)
            .is_some_and(|d| matches!(crate::pyval::get(d, "pinned"), Some(PyValue::Bool(true))));
        set(b, "id", id);
        set(b, "media_id", media_id);
        set(b, "pinned", PyValue::Bool(pinned));
    }
    Ok(dumps(&PyValue::List(briefs)))
}
