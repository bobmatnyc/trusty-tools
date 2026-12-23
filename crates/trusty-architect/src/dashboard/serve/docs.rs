//! The page and file routes: `/`, `/config.json`, `/live`, `/files`,
//! `/usage`, `/static`, `/vendor`, and the cached `/media` and `/briefs`
//! listings.
//!
//! Why: these routes read files the server was configured with; each must
//! refuse anything outside its fixed name list or root.
//! What: one function per `dashboard-serve.py` branch. `/files` resolves the
//! whole unquoted path under `local/briefs`; `/static` and `/vendor` serve
//! a fixed name list; `/media` and `/briefs` come from the media
//! [`super::SwrCache`] with an ETag (304 on a match).
//! Test: `page-*`, `config-*`, `live*`, `static-*`, `vendor-*`, `files-*`,
//! `usage-*`, `media-list*`, `briefs-*` in `tests/dashboard_serve_parity.rs`.

use std::path::PathBuf;

use super::ctx::{Ctx, Res, RouteError};
use super::guard::{console_origin, tailnet_origin};
use super::page::{inject, load_nav};
use super::reader::file_error;
use super::route::architect_get;
use super::url::unquote;
use crate::pyjson_load::PyValue;

/// `VENDOR_FILES`.
const VENDOR_FILES: [&str; 3] = ["marked.umd.js", "purify.min.js", "mermaid.min.js"];
/// `USAGE_FIELDS`.
const USAGE_FIELDS: [&str; 5] = ["ts", "pct5h", "reset5h", "pctwk", "resetwk"];

fn rev_or_missing(cx: &Ctx) -> Result<String, RouteError> {
    cx.st.rev().map_err(|e| {
        if e.missing {
            RouteError::Missing(e.path)
        } else {
            RouteError::Internal(format!("page rev: {}", e.path.display()))
        }
    })
}

fn read_text(p: &std::path::Path) -> Result<String, RouteError> {
    std::fs::read_to_string(p).map_err(|e| file_error(p, &e))
}

/// #12717: the page under the mount prefix, when the server has one.
fn adapted(cx: &Ctx, html: String) -> String {
    match &cx.st.prefix {
        Some(p) => p.adapt(&html),
        None => html,
    }
}

/// `GET /` and `/index.html`: the page with the shim.
pub(crate) fn page(cx: &mut Ctx) -> Res {
    if !super::route::get_only(cx)? {
        return Ok(());
    }
    let rev = rev_or_missing(cx)?;
    let mut html = read_text(&cx.st.opts.page)?;
    if let Some(chat) = cx.st.views.chat() {
        html = chat.inject(html);
    }
    let body = adapted(cx, inject(&html, &rev, true)).into_bytes();
    cx.send(200, body, "text/html; charset=utf-8", "no-store", None)
}

/// `GET /config.json`: the config plus nav (architect only), tailnet and console.
pub(crate) fn config(cx: &mut Ctx) -> Res {
    if !super::route::get_only(cx)? {
        return Ok(());
    }
    let o = &cx.st.opts;
    let mut d: Vec<(String, PyValue)> = o
        .config
        .iter()
        .map(|(k, v)| (k.clone(), PyValue::Str(v.clone())))
        .collect();
    let features = cx.st.views.features();
    let nav = if o.architect() {
        load_nav(&o.nav_file)
    } else {
        PyValue::List(Vec::new())
    };
    for (k, v) in [
        ("nav", nav),
        ("tailnet", PyValue::Str(tailnet_origin(&o.tailnet_names))),
        ("console", PyValue::Str(console_origin(&o.tailnet_names))),
    ] {
        match d.iter_mut().find(|(dk, _)| dk == k) {
            Some(slot) => slot.1 = v,
            None => d.push((k.to_owned(), v)),
        }
    }
    // #12717: `features` follows `console`, as `dashboard_http` orders it.
    if !features.is_empty() {
        let on = features
            .into_iter()
            .map(|(k, v)| (k.to_owned(), PyValue::Bool(v)))
            .collect();
        d.push(("features".to_owned(), PyValue::Dict(on)));
    }
    cx.send_value(200, &PyValue::Dict(d))
}

/// `GET /live` and `/live/kiosk`: the Live page, tokens link only.
pub(crate) fn live(cx: &mut Ctx) -> Res {
    if !architect_get(cx)? {
        return Ok(());
    }
    let html = read_text(&cx.st.opts.live_page)?;
    let rev = rev_or_missing(cx)?;
    let body = adapted(cx, inject(&html, &rev, false)).into_bytes();
    cx.send(200, body, "text/html; charset=utf-8", "no-store", None)
}

/// `GET /files/local/briefs/<rel>`: a regular file under the briefs dir, then
/// under the architect's archive roots (`brief_views.project_roots`), read-only.
pub(crate) fn files(cx: &mut Ctx) -> Res {
    let path = unquote(&cx.path);
    let prefix = "/files/local/briefs/";
    let Some(rel) = path.strip_prefix(prefix).filter(|_| !path.contains('\0')) else {
        return cx.err(404, "not_found", "no such file");
    };
    let mut bases = vec![cx.st.opts.briefs.clone()];
    let has_architect = (cx.st.opts.projects)()
        .iter()
        .any(|(k, _)| k == "architect");
    if has_architect {
        let lb = ["local".to_owned(), "briefs".to_owned()];
        bases.extend(
            cx.st
                .views
                .archive_roots("architect", &lb)
                .into_iter()
                .map(|r| r.join("local/briefs")),
        );
    }
    let found = bases.iter().find_map(|base| {
        let root = std::fs::canonicalize(base).ok()?;
        let real = std::fs::canonicalize(root.join(rel)).ok()?;
        (real.starts_with(&root) && real != root && real.is_file()).then_some(real)
    });
    let Some(real) = found else {
        return cx.err(404, "not_found", "no such file");
    };
    let data = std::fs::read(&real).map_err(|e| file_error(&real, &e))?;
    cx.send(200, data, "text/plain; charset=utf-8", "no-store", None)
}

/// `GET /usage/<account doc id>`: that account's last-24 h ledger samples.
pub(crate) fn usage(cx: &mut Ctx, parts: &[String]) -> Res {
    let label = match parts {
        [slug] => {
            let s = |v: &str| PyValue::Str(v.to_owned());
            match cx.st.store.get(&s("accounts"), &s(slug)) {
                Ok(d) => crate::pyval::get(&d.data, "account").cloned(),
                Err(crate::dashboard::store::py::PyStoreError::NotFound(_)) => None,
                Err(e) => return Err(e.into()),
            }
        }
        _ => None,
    };
    let label = label.filter(crate::pyval::truthy);
    let Some(label) = label else {
        return cx.err(404, "not_found", "no such account");
    };
    let now = cx.st.opts.clock.now_unix();
    let samples = usage_samples(&cx.st.opts.ledger, &label, now);
    cx.send_value(
        200,
        &PyValue::Dict(vec![("samples".into(), PyValue::List(samples))]),
    )
}

/// `usage_samples(ledger, account, now)`: oldest first; bad lines and other accounts skipped.
pub(crate) fn usage_samples(ledger: &std::path::Path, account: &PyValue, now: f64) -> Vec<PyValue> {
    let Ok(text) = std::fs::read_to_string(ledger) else {
        return Vec::new();
    };
    let cut = now - 24.0 * 3600.0;
    let mut out: Vec<(String, PyValue)> = Vec::new();
    for line in text.lines() {
        let Ok(r) = crate::pyjson_load::loads(line) else {
            continue;
        };
        let Some(PyValue::Str(ts)) = crate::pyval::get(&r, "ts") else {
            continue;
        };
        let Ok(t) = chrono::NaiveDateTime::parse_from_str(ts, "%Y-%m-%dT%H:%M:%SZ") else {
            continue;
        };
        let t = t.and_utc().timestamp() as f64;
        if crate::pyval::get(&r, "account") == Some(account) && t >= cut {
            let row = USAGE_FIELDS
                .iter()
                .map(|k| {
                    (
                        (*k).to_owned(),
                        crate::pyval::get(&r, k).cloned().unwrap_or(PyValue::Null),
                    )
                })
                .collect();
            out.push((ts.clone(), PyValue::Dict(row)));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.into_iter().map(|(_, v)| v).collect()
}

/// `GET /static/<name>`: `tokens.css` only.
pub(crate) fn static_file(cx: &mut Ctx, parts: &[String]) -> Res {
    let path: PathBuf = match parts {
        [n] if n == "tokens.css" => cx.st.opts.static_dir.join(n),
        _ => return cx.err(404, "not_found", "no such file"),
    };
    if !path.is_file() {
        return cx.err(404, "not_found", "no such file");
    }
    let data = std::fs::read(&path).map_err(|e| file_error(&path, &e))?;
    cx.send(200, data, "text/css; charset=utf-8", "no-store", None)
}

/// `GET /vendor/<name>`: the three pinned reader libraries.
pub(crate) fn vendor(cx: &mut Ctx, parts: &[String]) -> Res {
    let name = match parts {
        [n] if VENDOR_FILES.contains(&n.as_str()) => n,
        _ => return cx.err(404, "not_found", "no such file"),
    };
    let mut path = cx.st.opts.vendor_dir.join(name);
    if !path.is_file()
        && let Some(fb) = &cx.st.opts.vendor_fallback
    {
        path = fb.join(name);
    }
    if !path.is_file() {
        return cx.err(404, "not_found", "no such file");
    }
    let data = std::fs::read(&path).map_err(|e| file_error(&path, &e))?;
    cx.send(
        200,
        data,
        "application/javascript; charset=utf-8",
        "public, max-age=3600",
        None,
    )
}

fn cached_json(cx: &mut Ctx, kind: &str, key: Vec<String>, want: Vec<String>) -> Res {
    let views = std::sync::Arc::clone(&cx.st.views);
    let (k, w) = (kind.to_owned(), want);
    let built = cx.st.media.get((kind.to_owned(), key), move || {
        let (key, rows) = if k == "media" {
            let rows = if w.is_empty() {
                Ok("[]".to_owned())
            } else {
                views.media_rows(&w)
            };
            ("media", rows)
        } else {
            ("briefs", views.brief_rows())
        };
        let rows = rows.map_err(|e| e.to_string())?;
        let body = format!("{{\"{key}\": {rows}}}").into_bytes();
        let etag = format!("\"{}\"", &crate::sha1::sha1_hex(&body)[..20]);
        Ok((body, etag))
    });
    let (body, etag) = built.map_err(RouteError::Internal)?;
    cx.send_validated(body, &etag, "application/json; charset=utf-8")
}

/// `GET /media?type=diagram,image,file`.
pub(crate) fn media_list(cx: &mut Ctx) -> Res {
    let types: Vec<String> = match cx.query.iter().find(|(k, _)| k == "type") {
        Some((_, vs)) => vs
            .iter()
            .flat_map(|v| v.split(',').map(str::to_owned))
            .collect(),
        None => vec!["diagram".into(), "image".into()],
    };
    let mut key: Vec<String> = types;
    key.sort();
    key.dedup();
    let want: Vec<String> = key
        .iter()
        .filter(|t| matches!(t.as_str(), "diagram" | "image" | "file"))
        .cloned()
        .collect();
    cached_json(cx, "media", key, want)
}

/// `GET /briefs`.
pub(crate) fn briefs(cx: &mut Ctx) -> Res {
    cached_json(cx, "briefs", Vec::new(), Vec::new())
}
