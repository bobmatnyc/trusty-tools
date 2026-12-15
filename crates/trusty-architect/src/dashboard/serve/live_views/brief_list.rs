//! `/briefs` and `/media` rows for [`LiveViews`]: `list_briefs` and the
//! server's `_brief_rows` and `_media`.
//!
//! Why: the media and brief views are ported (`views::media`,
//! `views::briefs`), but both take the brief list as input and
//! `list_briefs` (dashboard-serve.py) was not, so both routes answered 404
//! (#12717 PR3a-2).
//! What: [`list_briefs`] walks each project's brief folders as `os.walk`
//! does, then adds the archived briefs and the registry briefs, marks
//! `for_owner`/`replaces`/`replaced_by`, and sorts newest first by `(mtime,
//! date, path)`. [`BriefView`] answers `media_rows` and `brief_rows` over that
//! list, and in architect mode syncs the `B` ids in the server's store and
//! marks For you from the open items.
//! Departure (fail closed, #12717 ruling): a brief folder that exists but
//! cannot be listed is an error (the route's 500) where `os.walk` skipped
//! it. As in the script, an archived file that vanishes mid-list is skipped.
//! Departure (#12717 ruling): a malformed registry line (not JSON, or a
//! `path`, `created`, `id` or `replaces` of a type the listing cannot read)
//! is skipped, where the script raised; only an unreadable registry is a 500.
//! Known gap: a registry row whose `project` is not a string reads as an
//! unknown project.
//! Test: `brief_rows_match_the_python_golden`,
//! `media_rows_match_the_python_golden`,
//! `brief_rows_unlistable_folder_is_a_500`,
//! `brief_rows_unreadable_brief_is_a_500`,
//! `brief_rows_skip_malformed_registry_lines`,
//! `brief_rows_unreadable_registry_is_a_500` (tests/dashboard_live_views_pr3a2.rs),
//! and `relpath_matches_python`.
// #12717: PR3a-2, `list_briefs` and the brief and media rows.

use std::collections::HashSet;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{LiveError, LiveViews};
use crate::dashboard::serve::ServeOptions;
use crate::dashboard::serve::reader::{MAX_DOC, denied, doc_denied, resolve_doc};
use crate::dashboard::views::brief_scan::date_prefix;
use crate::dashboard::views::briefs::{self as bv, ParseCache, archived_files, project_roots};
use crate::dashboard::views::media_ids::MediaStore;
use crate::dashboard::views::{ViewsError, dumps, get_attr, media};
use crate::lifecycle::pyos::{join, realpath};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{truthy, type_name};

/// `BRIEF_DIRS["architect"]`.
const ARCHITECT_DIRS: [&str; 2] = ["docs/briefs", "local/briefs"];
/// `BRIEF_DIRS.get(project, ("docs/briefs",))`.
const PROJECT_DIRS: [&str; 1] = ["docs/briefs"];

/// A listed brief's `(project, path)`.
type Key = (String, String);

fn brief_dirs(project: &str) -> &'static [&'static str] {
    if project == "architect" {
        &ARCHITECT_DIRS
    } else {
        &PROJECT_DIRS
    }
}

/// A field of a parsed brief (`None` when absent).
fn field(parsed: &PyValue, k: &str) -> PyValue {
    crate::pyval::get(parsed, k)
        .cloned()
        .unwrap_or(PyValue::Null)
}

/// `v or name`.
fn or_name(v: PyValue, name: &str) -> PyValue {
    if truthy(&v) {
        v
    } else {
        PyValue::Str(name.to_owned())
    }
}

/// `datetime.fromtimestamp(st_mtime, timezone.utc).strftime("%Y-%m-%d")`.
fn mtime_date(st: &Metadata) -> String {
    chrono::DateTime::from_timestamp(st.mtime(), 0)
        .map(|t| t.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// `os.path.relpath(path, start).split(os.sep)` for two absolute real paths.
pub(crate) fn relpath(path: &str, start: &str) -> Vec<String> {
    let p: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let s: Vec<&str> = start.split('/').filter(|s| !s.is_empty()).collect();
    let common = p.iter().zip(&s).take_while(|(a, b)| a == b).count();
    let mut out: Vec<String> = std::iter::repeat_n("..".to_owned(), s.len() - common).collect();
    out.extend(p[common..].iter().map(|x| (*x).to_owned()));
    if out.is_empty() {
        out.push(".".to_owned());
    }
    out
}

/// The row fields that differ by source.
struct Head {
    title: PyValue,
    brief_id: PyValue,
    date: String,
}

/// One brief row, in the script's key order.
fn row(
    project: &str,
    rel: &[String],
    head: Head,
    st: &Metadata,
    parsed: &PyValue,
    moved: bool,
) -> PyValue {
    let int = |n: i64| PyValue::Int(PyInt::Small(n));
    let mut pairs = vec![
        ("project", PyValue::Str(project.to_owned())),
        ("path", PyValue::Str(rel.join("/"))),
        ("title", head.title),
        ("brief_id", head.brief_id),
        ("date", PyValue::Str(head.date)),
        ("size", int(i64::try_from(st.len()).unwrap_or(i64::MAX))),
        ("words", field(parsed, "words")),
        ("mtime", int(st.mtime())),
    ];
    if moved {
        pairs.push(("moved", PyValue::Bool(true)));
    }
    pairs.push(("for_owner", field(parsed, "for_owner")));
    pairs.push(("replaces", field(parsed, "replaces")));
    PyValue::Dict(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

/// `(b["project"], b["path"])` of every row.
fn keys(rows: &[PyValue]) -> HashSet<Key> {
    rows.iter()
        .filter_map(|r| {
            match (
                crate::pyval::get(r, "project"),
                crate::pyval::get(r, "path"),
            ) {
                (Some(PyValue::Str(p)), Some(PyValue::Str(q))) => Some((p.clone(), q.clone())),
                _ => None,
            }
        })
        .collect()
}

/// `(mtime, date, path)`, the sort key.
fn sort_key(r: &PyValue) -> (i64, String, String) {
    let s = |k| match crate::pyval::get(r, k) {
        Some(PyValue::Str(s)) => s.clone(),
        _ => String::new(),
    };
    let m = match crate::pyval::get(r, "mtime") {
        Some(PyValue::Int(PyInt::Small(n))) => *n,
        _ => 0,
    };
    (m, s("date"), s("path"))
}

/// `(row.get("created") or "")[:10]`.
fn created10(r: &PyValue) -> Result<String, ViewsError> {
    match get_attr(r, "created")? {
        Some(PyValue::Str(s)) => Ok(s.chars().take(10).collect()),
        Some(v) if truthy(v) => Err(ViewsError::new(
            "TypeError",
            format!("'{}' object is not subscriptable", type_name(v)),
        )),
        _ => Ok(String::new()),
    }
}

/// The inputs every listing step reads.
struct Lister<'a> {
    projects: &'a [(String, PathBuf)],
    pairs: Vec<(String, String)>,
    archive_root: &'a str,
    cache: &'a ParseCache,
}

impl Lister<'_> {
    /// `resolve_doc(projects, project, rel)` over the checkout, then the archive.
    fn resolve(&self, project: &str, rel: &[String]) -> Option<String> {
        let extra = || {
            project_roots(&self.pairs, project, rel, self.archive_root)
                .into_iter()
                .skip(1)
                .map(PathBuf::from)
                .collect::<Vec<_>>()
        };
        resolve_doc(self.projects, project, rel, &extra).map(|p| p.to_string_lossy().into_owned())
    }

    /// One `os.walk` directory: its `.md` files, then its subdirectories.
    fn walk(
        &self,
        dir: &Path,
        rel: &[String],
        project: &str,
        out: &mut Vec<PyValue>,
    ) -> Result<(), ViewsError> {
        let at = dir.to_string_lossy();
        let list = match std::fs::read_dir(dir) {
            Ok(l) => l,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                return Ok(());
            }
            // #12717: fail closed; `os.walk` skipped a folder it could not list.
            Err(e) => return Err(bv::os_err(&e, &at)),
        };
        let (mut dirs, mut files) = (Vec::new(), Vec::new());
        for entry in list {
            let entry = entry.map_err(|e| bv::os_err(&e, &at))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if std::fs::metadata(entry.path()).is_ok_and(|m| m.is_dir()) {
                dirs.push(name);
            } else {
                files.push(name);
            }
        }
        for name in files.into_iter().filter(|n| n.ends_with(".md")) {
            let mut r = rel.to_vec();
            r.push(name.clone());
            let Some(real) = self.resolve(project, &r) else {
                continue;
            };
            let st = std::fs::metadata(&real).map_err(|e| bv::os_err(&e, &real))?;
            if st.len() > MAX_DOC {
                continue;
            }
            let parsed = bv::parse_brief(&real, Some(self.cache))?;
            let head = Head {
                title: or_name(field(&parsed, "title"), &name),
                brief_id: field(&parsed, "brief_id"),
                date: date_prefix(&name).unwrap_or_else(|| mtime_date(&st)),
            };
            out.push(row(project, &r, head, &st, &parsed, false));
        }
        for d in dirs.into_iter().filter(|d| !d.starts_with('.')) {
            let p = dir.join(&d);
            if std::fs::symlink_metadata(&p).is_ok_and(|m| !m.file_type().is_symlink()) {
                let mut r = rel.to_vec();
                r.push(d);
                self.walk(&p, &r, project, out)?;
            }
        }
        Ok(())
    }

    /// `_archived_briefs(projects, seen)`.
    fn archived(&self, seen: &HashSet<Key>, out: &mut Vec<PyValue>) {
        for (project, rel, real) in archived_files(&self.pairs, self.archive_root) {
            let path = rel.join("/");
            if seen.contains(&(project.clone(), path)) || doc_denied(&rel) {
                continue;
            }
            // As the script: a file removed since the walk skips its entry.
            let Ok(st) = std::fs::metadata(&real) else {
                continue;
            };
            if st.len() > MAX_DOC {
                continue;
            }
            let Ok(parsed) = bv::parse_brief(&real, Some(self.cache)) else {
                continue;
            };
            let name = rel.last().map_or("", String::as_str);
            let head = Head {
                title: or_name(field(&parsed, "title"), name),
                brief_id: field(&parsed, "brief_id"),
                date: date_prefix(name).unwrap_or_else(|| mtime_date(&st)),
            };
            out.push(row(&project, &rel, head, &st, &parsed, true));
        }
    }

    /// `_registry_briefs(projects, seen, registry)`.
    fn registry(
        &self,
        reg: &[PyValue],
        seen: &mut HashSet<Key>,
        out: &mut Vec<PyValue>,
    ) -> Result<(), ViewsError> {
        for r in reg {
            let Some(PyValue::Str(project)) = get_attr(r, "project")? else {
                continue;
            };
            let Some((_, root)) = self.projects.iter().find(|(k, _)| k == project) else {
                continue;
            };
            let path_ok = get_attr(r, "path")?.is_some_and(truthy);
            if root.as_os_str().is_empty() || !path_ok || !get_attr(r, "id")?.is_some_and(truthy) {
                continue;
            }
            // #12717: `read_registry_usable` already dropped a non-string path.
            let PyValue::Str(path) = bv::item(r, "path")? else {
                continue;
            };
            let root = root.to_string_lossy();
            let full = if path.starts_with('/') {
                path.clone()
            } else {
                join(&root, path)
            };
            let rel = relpath(&realpath(&full), &realpath(&root));
            let key = (project.clone(), rel.join("/"));
            if rel[0] == ".." || seen.contains(&key) {
                continue;
            }
            let Some(real) = self.resolve(project, &rel) else {
                continue;
            };
            let st = std::fs::metadata(&real).map_err(|e| bv::os_err(&e, &real))?;
            if st.len() > MAX_DOC {
                continue;
            }
            let parsed = bv::parse_brief(&real, Some(self.cache))?;
            let name = rel.last().map_or("", String::as_str);
            let date = match date_prefix(name) {
                Some(d) => d,
                None => Some(created10(r)?)
                    .filter(|c| !c.is_empty())
                    .unwrap_or_else(|| mtime_date(&st)),
            };
            let head = Head {
                title: or_name(
                    get_attr(r, "title")?.cloned().unwrap_or(PyValue::Null),
                    name,
                ),
                brief_id: bv::item(r, "id")?.clone(),
                date,
            };
            seen.insert(key);
            out.push(row(project, &rel, head, &st, &parsed, false));
        }
        Ok(())
    }
}

/// Why: the brief list `/briefs` shows and `/media` joins for its id sync
/// (`list_briefs(projects, registry)`).
/// What: every readable `.md` under each project's brief folders (the
/// `architect` project also `local/briefs`), each through `resolve_doc` and
/// at most `MAX_DOC` bytes, then the archived and registry briefs, the
/// owner and replacement flags, newest first by `(mtime, date, path)`.
/// Malformed registry lines, and file rows whose ids cannot be numbered, are
/// skipped (#12717 rulings).
/// Test: `brief_rows_match_the_python_golden`,
/// `brief_rows_unlistable_folder_is_a_500`, `brief_rows_unreadable_brief_is_a_500`,
/// `brief_rows_skip_malformed_registry_lines`, `brief_rows_unreadable_registry_is_a_500`.
///
/// # Errors
/// A brief folder that cannot be listed, a brief that cannot be stat'ed or
/// read, an unreadable registry, or what the marking lets escape.
pub(crate) fn list_briefs(
    projects: &[(String, PathBuf)],
    archive_root: &str,
    registry: &Path,
    cache: &ParseCache,
) -> Result<Vec<PyValue>, ViewsError> {
    let pairs = projects
        .iter()
        .map(|(k, v)| (k.clone(), v.to_string_lossy().into_owned()))
        .collect();
    let lister = Lister {
        projects,
        pairs,
        archive_root,
        cache,
    };
    let mut out = Vec::new();
    for (project, root) in projects.iter().filter(|(_, r)| !r.as_os_str().is_empty()) {
        for sub in brief_dirs(project) {
            let segs: Vec<String> = sub.split('/').map(str::to_owned).collect();
            lister.walk(&root.join(sub), &segs, project, &mut out)?;
        }
    }
    lister.archived(&keys(&out), &mut out);
    // #12717 ruling 15:39Z: one file row the marking cannot number is skipped, not a 500.
    out.retain(ids_readable);
    // #12717: malformed registry lines are skipped, not a 500 (ruling 15:28Z).
    let reg =
        crate::writers::brief_ids::read_registry_usable(registry).map_err(|l| bv::last_line(&l))?;
    let mut seen = keys(&out);
    lister.registry(&reg, &mut seen, &mut out)?;
    bv::mark_for_owner_and_replaced(&mut out, &reg)?;
    out.sort_by_key(|r| std::cmp::Reverse(sort_key(r)));
    Ok(out)
}

/// Why: one brief whose ids the marking cannot read must not make `/briefs`
/// answer 500 (#12717 ruling 15:39Z); the static views keep the script's raise.
/// What: true when the row's `brief_id` (if set) and every header `replaces`
/// entry read through the view's `number`. The parser only yields grammar
/// ids, so this guards a row it may yield later, not one it yields today.
/// Test: `ids_readable_rejects_a_row_the_marking_cannot_number`,
/// `brief_rows_list_a_brief_whose_id_marker_is_malformed`.
pub(super) fn ids_readable(r: &PyValue) -> bool {
    let num_ok = |v: &PyValue| bv::number(v).is_ok();
    let id_ok = crate::pyval::get(r, "brief_id")
        .filter(|b| truthy(b))
        .is_none_or(num_ok);
    let replaces_ok = match crate::pyval::get(r, "replaces") {
        Some(PyValue::List(l)) => l.iter().all(num_ok),
        _ => true,
    };
    id_ok && replaces_ok
}

/// The brief and media views: the parse cache, the registry and, in
/// architect mode, the media ids in the server's store.
pub(super) struct BriefView {
    parse: ParseCache,
    registry: PathBuf,
    media: Option<MediaStore>,
}

impl BriefView {
    /// The views over the store and `local/briefs` that `opts` names.
    ///
    /// # Errors
    /// The store cannot open.
    pub(super) fn new(opts: &ServeOptions) -> Result<Self, LiveError> {
        // B ids: the architect dash only, as the script.
        let media = if opts.architect() {
            Some(MediaStore::over(crate::dashboard::serve::api::open_store(
                opts,
            )?))
        } else {
            None
        };
        Ok(Self {
            parse: ParseCache::default(),
            registry: opts.briefs.join("registry.jsonl"),
            media,
        })
    }

    /// The media ids' store; `None` outside architect mode.
    // #12717: PR3c-1, the media archive writes through the same store.
    pub(super) fn media(&self) -> Option<&MediaStore> {
        self.media.as_ref()
    }

    /// `list_briefs(server.projects())` as JSON.
    fn listed(&self, v: &LiveViews) -> Result<String, ViewsError> {
        let rows = list_briefs(
            &(v.projects)(),
            &v.src.archive_root,
            &self.registry,
            &self.parse,
        )?;
        Ok(dumps(&PyValue::List(rows)))
    }

    /// `dashboard_media.media_rows(store, projects, want, _denied, list_briefs(...))`.
    pub(super) fn media_rows(&self, v: &LiveViews, want: &[String]) -> Result<String, ViewsError> {
        let briefs = self.listed(v)?;
        let types: Vec<&str> = want.iter().map(String::as_str).collect();
        let pairs = v.project_pairs();
        media::media_rows(
            self.media.as_ref(),
            &pairs,
            &types,
            &denied,
            &briefs,
            &v.src.archive_root,
        )
    }

    /// `_brief_rows`: `brief_rows(...)`, then in architect mode `mark_for_you`
    /// over the open items with the pinned rows.
    pub(super) fn brief_rows(&self, v: &LiveViews) -> Result<String, ViewsError> {
        let briefs = self.listed(v)?;
        let pairs = v.project_pairs();
        let store = self.media.as_ref();
        let rows = media::brief_rows(store, &pairs, &briefs, &denied, &v.src.archive_root)?;
        if store.is_none() {
            return Ok(rows);
        }
        let mut rows = bv::load_list(&rows)?;
        let mut pins = Vec::new();
        for b in rows
            .iter()
            .filter(|b| crate::pyval::get(b, "pinned").is_some_and(truthy))
        {
            pins.push((
                bv::item(b, "project")?.clone(),
                bv::item(b, "path")?.clone(),
            ));
        }
        let docs = v
            .items
            .list_docs(&PyValue::Str("items".into()), None, None, false, None)
            .map_err(|e| ViewsError::new(e.class(), e.to_string()))?;
        let open: Vec<PyValue> = docs
            .into_iter()
            .map(|d| d.data)
            .filter(crate::dashboard::serve::items::is_open_item)
            .collect();
        bv::mark_for_you(&mut rows, &open, &pins)?;
        Ok(dumps(&PyValue::List(rows)))
    }
}

#[cfg(test)]
#[path = "brief_list_tests.rs"]
mod tests;
