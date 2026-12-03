//! The doc reader: `resolve_doc` and its refusals, `GET`/`PUT /doc`,
//! `/doc-sync` and `/media-file`.
//!
//! Why: the page opens Markdown files from any allowed project root, and the
//! owner edits them online; nothing outside the root, no dot directory, no
//! dependency tree and no secret-named file may be read or written.
//! What: [`resolve_doc`] is the one path check, over the live root then the
//! archive roots the seam names (`brief_views.project_roots`) (each segment unquoted by the
//! caller; `..`, empty, absolute or NUL segments, non-`.md`, denied names
//! and a resolved path outside the root all give `None`). [`doc_put`]
//! overwrites an existing doc atomically under the server's edit lock when
//! the caller's `base_sha256` still matches, and logs one line to
//! `<inbox>/doc-edits.jsonl`.
//! Test: `doc-*` and `media-file*` cases in `tests/dashboard_serve_parity.rs`.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use super::ctx::{Ctx, Res, RouteError};
use super::guard::origin_allowed;
use super::url::unquote;
use crate::pyjson_load::PyValue;
use crate::pyval::get;

/// `MAX_DOC`.
pub(crate) const MAX_DOC: u64 = 4 << 20;
/// `MAX_EDIT`.
const MAX_EDIT: usize = 1 << 20;
const DENY_DIRS: [&str; 2] = ["node_modules", "target"];

/// `fnmatch` for patterns made of `*` and literals.
fn glob(pat: &str, name: &str) -> bool {
    let parts: Vec<&str> = pat.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if parts.len() == 1 {
        return pat == name;
    }
    if !name.starts_with(first) || name.len() < first.len() + last.len() || !name.ends_with(last) {
        return false;
    }
    let mut rest = &name[first.len()..name.len() - last.len()];
    for mid in &parts[1..parts.len() - 1] {
        match rest.find(mid) {
            Some(i) => rest = &rest[i + mid.len()..],
            None => return false,
        }
    }
    true
}

/// `_denied(segments, filename)`: a dot segment, a dependency tree, or a secret-like name.
pub(crate) fn denied(segs: &[String], filename: &str) -> bool {
    if segs
        .iter()
        .any(|x| x.starts_with('.') || DENY_DIRS.contains(&x.as_str()))
    {
        return true;
    }
    let low = filename.to_lowercase();
    ["*secret*", "*credential*", "*.env*"]
        .iter()
        .any(|g| glob(g, &low))
}

fn in_briefs(segs: &[String]) -> bool {
    (0..segs.len().saturating_sub(2))
        .any(|i| matches!(segs[i].as_str(), "docs" | "local") && segs[i + 1] == "briefs")
}

/// `_doc_denied(segments)`: `_denied` with the `.trusty-mpm` plans allowed
/// and the secret-name globs relaxed for prose under a briefs folder.
pub(crate) fn doc_denied(segments: &[String]) -> bool {
    let mut segs = segments;
    if segs.len() > 1 && segs[0] == ".trusty-mpm" {
        if segs[1] == "sessions" {
            return true;
        }
        segs = &segs[1..];
    }
    let last = segments.last().map_or("", String::as_str);
    if in_briefs(segs) && last.ends_with(".md") {
        return segs
            .iter()
            .any(|x| x.starts_with('.') || DENY_DIRS.contains(&x.as_str()))
            || glob("*.env*", &last.to_lowercase());
    }
    denied(segs, last)
}

/// `resolve_doc(projects, project, rel_segments)`: the live root first, then
/// `extra` (the archive roots); a resolved path that is denied ends the search.
pub(crate) fn resolve_doc(
    projects: &[(String, PathBuf)],
    project: &str,
    rel: &[String],
    extra: &dyn Fn() -> Vec<PathBuf>,
) -> Option<PathBuf> {
    let live = projects
        .iter()
        .find(|(k, _)| k == project)
        .map(|(_, v)| v)?;
    if live.as_os_str().is_empty() {
        return None;
    }
    if rel.is_empty() {
        return None;
    }
    if rel
        .iter()
        .any(|s| matches!(s.as_str(), "" | "." | "..") || s.contains(['/', '\\', '\0']))
    {
        return None;
    }
    if !rel.last().is_some_and(|l| l.ends_with(".md")) || doc_denied(rel) {
        return None;
    }
    let mut roots = vec![live.clone()];
    roots.extend(extra());
    for root in roots {
        let Ok(root_real) = std::fs::canonicalize(&root) else {
            continue;
        };
        let mut p = root_real.clone();
        p.extend(rel);
        let Ok(real) = std::fs::canonicalize(&p) else {
            continue;
        };
        let inside = real.starts_with(&root_real) && real != root_real;
        if !inside || !real.to_string_lossy().ends_with(".md") || !real.is_file() {
            continue;
        }
        let rsegs: Vec<String> = real
            .strip_prefix(&root_real)
            .ok()?
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        return (!doc_denied(&rsegs)).then_some(real);
    }
    None
}

/// The unquoted segments after `/<prefix>/`.
pub(crate) fn segs(path: &str) -> Vec<String> {
    path.split('/').skip(2).map(unquote).collect()
}

fn resolve(cx: &Ctx) -> Option<PathBuf> {
    let s = segs(&cx.path);
    let (project, rel) = s.split_first()?;
    let extra = || cx.st.views.archive_roots(project, rel);
    resolve_doc(&(cx.st.opts.projects)(), project, rel, &extra)
}

/// `GET /doc/<project>/<rel>`.
pub(crate) fn doc_get(cx: &mut Ctx) -> Res {
    let real = resolve(cx).filter(|r| std::fs::metadata(r).is_ok_and(|m| m.len() <= MAX_DOC));
    let Some(real) = real else {
        return cx.err(404, "not_found", "no such document");
    };
    let data = std::fs::read(&real).map_err(|e| file_error(&real, &e))?;
    cx.extra = vec![
        ("X-Doc-Sha256", crate::sha256::sha256_hex(&data)),
        ("X-Doc-Path", real.to_string_lossy().into_owned()),
    ];
    cx.send(200, data, "text/plain; charset=utf-8", "no-store", None)
}

/// An `OSError` reading `path`.
pub(crate) fn file_error(path: &Path, e: &std::io::Error) -> RouteError {
    if e.kind() == std::io::ErrorKind::NotFound {
        RouteError::Missing(path.to_owned())
    } else {
        RouteError::Internal(format!("{}: {e}", path.display()))
    }
}

/// `PUT /doc/<project>/<rel>` `{text, base_sha256}`.
pub(crate) fn doc_put(cx: &mut Ctx) -> Res {
    if !cx.st.opts.architect() {
        return cx.err(404, "not_found", "no such path");
    }
    let origin_ok = cx
        .header("Origin")
        .is_some_and(|o| origin_allowed(o, cx.st.opts.port, &cx.st.opts.tailnet_names));
    if !origin_ok {
        return cx.err(403, "permission_denied", "same-origin Origin required");
    }
    let real = resolve(cx).filter(|r| !format!("{}/", r.display()).contains("/.git/"));
    let Some(real) = real else {
        return cx.err(404, "not_found", "no such document");
    };
    let Some(n) = cx.content_length("") else {
        return cx.err(400, "bad_request", "bad Content-Length");
    };
    if n > 4 * MAX_EDIT {
        return cx.err(413, "too_large", "request body too large");
    }
    let raw = cx.conn.read_body(n)?;
    let text = if raw.is_empty() {
        Some("{}".to_owned())
    } else {
        String::from_utf8(raw).ok()
    };
    let Some(obj) = text.and_then(|t| crate::pyjson_load::loads(&t).ok()) else {
        return cx.err(400, "bad_request", "request body is not valid JSON");
    };
    let (Some(PyValue::Str(text)), Some(PyValue::Str(base))) =
        (get(&obj, "text"), get(&obj, "base_sha256"))
    else {
        return cx.err(
            400,
            "bad_request",
            "body needs text and base_sha256 strings",
        );
    };
    if base.is_empty() {
        return cx.err(
            400,
            "bad_request",
            "body needs text and base_sha256 strings",
        );
    }
    let data = text.as_bytes();
    if data.len() > MAX_EDIT {
        return cx.err(413, "too_large", "document over 1 MB");
    }
    let cur = {
        let _held = cx.st.doc_put.lock().unwrap_or_else(|p| p.into_inner());
        let old = std::fs::read(&real).map_err(|e| file_error(&real, &e))?;
        let cur = crate::sha256::sha256_hex(&old);
        if cur != *base {
            let v = PyValue::Dict(vec![
                (
                    "error".into(),
                    PyValue::Str("document changed on disk".into()),
                ),
                ("code".into(), PyValue::Str("conflict".into())),
                ("sha256".into(), PyValue::Str(cur)),
            ]);
            return cx.send_value(409, &v);
        }
        replace_atomic(&real, data).map_err(|e| RouteError::Internal(format!("doc edit: {e}")))?;
        cur
    };
    let new = crate::sha256::sha256_hex(data);
    let segs = segs(&cx.path);
    let row = PyValue::Dict(vec![
        (
            "ts".into(),
            PyValue::Str(crate::classify::alerts::iso(
                cx.st.opts.clock.now_unix().floor(),
            )),
        ),
        ("project".into(), PyValue::Str(segs[0].clone())),
        ("rel".into(), PyValue::Str(segs[1..].join("/"))),
        ("old_sha256".into(), PyValue::Str(cur)),
        ("new_sha256".into(), PyValue::Str(new.clone())),
        ("bytes".into(), super::page::int(data.len() as i64)),
    ]);
    let log = (|| -> std::io::Result<()> {
        std::fs::create_dir_all(&cx.st.opts.inbox)?;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(cx.st.opts.inbox.join("doc-edits.jsonl"))?;
        writeln!(f, "{}", crate::pyval::dumps(&row, None, true))
    })();
    if let Err(e) = log {
        tracing::warn!("doc-edits log write failed: {e}");
    }
    let v = PyValue::Dict(vec![
        ("ok".into(), PyValue::Bool(true)),
        ("sha256".into(), PyValue::Str(new)),
        ("bytes".into(), super::page::int(data.len() as i64)),
    ]);
    cx.send_value(200, &v)
}

/// Writes `data` over `real` through a temp file in its directory: mode kept, fsync, rename.
fn replace_atomic(real: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(real)?.permissions().mode() & 0o7777;
    let dir = real.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        ".doc-edit-{}-{}",
        std::process::id(),
        crate::sha1::sha1_hex(&data[..data.len().min(64)])
    ));
    let res = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.flush()?;
        f.sync_all()?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
        std::fs::rename(&tmp, real)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// `GET /doc-sync/<project>/<rel>[?refresh=1]`.
pub(crate) fn doc_sync(cx: &mut Ctx) -> Res {
    let Some(real) = resolve(cx) else {
        return cx.err(404, "not_found", "no such document");
    };
    let refresh = cx
        .query
        .iter()
        .any(|(k, v)| k == "refresh" && v.len() == 1 && v[0] == "1");
    match cx.st.views.doc_sync(&real, refresh)? {
        Some(body) => cx.send_json(200, &body),
        None => cx.send_value(
            200,
            &PyValue::Dict(vec![("share".into(), PyValue::Bool(false))]),
        ),
    }
}

/// `GET /media-file/<project>/<rel>`: ETag from mtime and size; SVG under a sandbox CSP.
pub(crate) fn media_file(cx: &mut Ctx) -> Res {
    let s = segs(&cx.path);
    let found = s
        .split_first()
        .and_then(|(project, rel)| cx.st.views.resolve_media(project, rel));
    let Some((real, ctype)) = found else {
        return cx.err(404, "not_found", "no such file");
    };
    let md = std::fs::metadata(&real).map_err(|e| file_error(&real, &e))?;
    let ns = md
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    let etag = format!("\"{ns:x}-{:x}\"", md.len());
    let hit = cx
        .header("If-None-Match")
        .unwrap_or("")
        .split(',')
        .any(|x| x.trim() == etag);
    if hit {
        return cx.send_validated(Vec::new(), &etag, &ctype);
    }
    let data = std::fs::read(&real).map_err(|e| file_error(&real, &e))?;
    cx.csp = Some("sandbox; default-src 'none'; style-src 'unsafe-inline'".into());
    cx.send_validated(data, &etag, &ctype)
}
