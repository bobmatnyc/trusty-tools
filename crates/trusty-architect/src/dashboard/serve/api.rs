//! `Handler._api` and `_attach`: the JSON store API, and the server state
//! built from the options.
//!
//! Why: the page reads and writes its documents through `/api/<coll>[/<id>]`
//! with versioned writes (409 on an `if_version` mismatch) and an ETag on
//! every list.
//! What: [`api`] serves `/api/user`, `/api/media-archive/<id>`,
//! `/api/updates/check`, `/api/batch`, list/add on `/api/<coll>` and
//! get/put/patch/delete on `/api/<coll>/<id>` over the server's
//! [`PyStore`]. The items list drops selftest canaries, filters by
//! `open` and `view`, and folds the computed `project`/`movement` fields into
//! its revision. [`attach`] is `/api/attach`. [`new_state`] opens the store
//! and the caches.
//! Test: `store-*`, `api-attach-*`, `api-updates-*` in
//! `tests/dashboard_serve_parity.rs`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::ctx::{Ctx, Res, RouteError, store_error};
use super::events::{Broker, INTERVAL, VersionSource};
use super::items::{ITEM_VIEWS, in_item_view, is_open_item, rev_of};
use super::url::{first, unquote};
use super::{DiskSwr, HarnessCache, ServeError, ServeOptions, State, SwrCache, Views};
use crate::dashboard::store::py::{Fmt, Options, PyDocOut, PyStore, check_id};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{dumps, get, int_text};

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_owned())
}

/// The server's document store for `opts`; reads open nothing for writing.
// #12717: shared with `annotated::StoreSteps`, the production step reader.
pub(super) fn open_store(opts: &ServeOptions) -> Result<PyStore, ServeError> {
    let o = Options {
        fmt: Some(opts.store_format.clone()),
        ..Options::default()
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    PyStore::new(
        &opts.store_root.to_string_lossy(),
        o,
        &|_| None,
        &cwd,
        opts.schema_dir.clone(),
        Arc::clone(&opts.clock),
    )
    .map_err(|e| ServeError::Store(e.to_string()))
}

/// The handler state for `opts`.
///
/// # Errors
/// The store could not be opened.
pub(crate) fn new_state(opts: ServeOptions, views: Arc<dyn Views>) -> Result<State, ServeError> {
    let store = open_store(&opts)?;
    let hp = |n: &str| opts.viz_cache_dir.as_ref().map(|d| d.join(n));
    let store = Arc::new(store);
    Ok(State {
        // #13508: the SSE watcher reads the store the routes serve.
        events: Broker::new(Arc::clone(&store) as Arc<dyn VersionSource>, INTERVAL),
        store,
        revs: super::page::RevCache::default(),
        gzip: super::gzip::GzipMemo::default(),
        media: SwrCache::new(opts.media_ttl),
        viz: DiskSwr::new(opts.viz_cache_dir.clone()),
        harness: HarnessCache::new(super::harness_cache::CACHE_TTL, true, hp("harness.json")),
        harness_fast: HarnessCache::new(
            super::harness_cache::CACHE_TTL,
            true,
            hp("harness-fast.json"),
        ),
        fleet: HarnessCache::new(super::harness_cache::CACHE_TTL, false, None),
        harness_state: Arc::default(),
        hbody: Mutex::new(None),
        doc_put: Mutex::new(()),
        view_memo: super::view_memo::ViewMemo::default(),
        views,
        prefix: None,
        opts,
    })
}

impl VersionSource for PyStore {
    /// The collections a route can serve. A missing root is an error: the
    /// store's own listing reads it as empty (#13508). A directory whose name
    /// is no collection name is left out, since every read of it is refused.
    fn collections(&self) -> Result<Vec<String>, String> {
        std::fs::metadata(&self.root).map_err(|e| format!("store root {}: {e}", self.root))?;
        let mut names = PyStore::collections(self).map_err(|e| e.to_string())?;
        names.retain(|n| check_id("collection", &s(n)).is_ok());
        Ok(names)
    }

    fn stamp(&self, coll: &str) -> Option<(i128, u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        let path = match self.fmt {
            Fmt::Jsonl => crate::dashboard::pyjsonl::coll_path(&self.root, coll),
            Fmt::Dir => crate::dashboard::pyjsonl::join(&self.root, coll),
        };
        let md = std::fs::metadata(path).ok()?;
        let ns = i128::from(md.mtime()) * 1_000_000_000 + i128::from(md.mtime_nsec());
        Some((ns, md.len(), md.ino()))
    }

    /// Read through the list memo's file cache, so only a changed file is
    /// parsed; `coll`'s memoised list is dropped first, as it may be old. The
    /// other collections' memos stay (#13508).
    fn versions(&self, coll: &str) -> Result<BTreeMap<String, i64>, String> {
        self.invalidate_coll(coll);
        let (docs, _) = self
            .list_docs_shared_gen(&s(coll), None, None, false, None)
            .map_err(|e| e.to_string())?;
        Ok(docs
            .iter()
            .map(|d| {
                let v = match &d.version {
                    PyInt::Small(n) => *n,
                    PyInt::Big(_) => i64::MAX,
                };
                (d.id.clone(), v)
            })
            .collect())
    }

    /// #13508: the list memo answers one read with the old list after another
    /// process's write; the page's read for an event must get the new one.
    fn refresh(&self, coll: &str) {
        self.invalidate_coll(coll);
    }
}

/// `{"id", "version", "data"}` of a document.
pub(crate) fn doc_value(d: &PyDocOut) -> PyValue {
    PyValue::Dict(vec![
        ("id".into(), s(&d.id)),
        ("version".into(), PyValue::Int(d.version.clone())),
        ("data".into(), d.data.clone()),
    ])
}

fn op_value(o: &crate::dashboard::store::py::OpOut) -> PyValue {
    let mut v = vec![
        ("collection".into(), s(&o.collection)),
        ("id".into(), s(&o.id)),
    ];
    match &o.version {
        Some(n) => v.push(("version".into(), PyValue::Int(n.clone()))),
        None => v.push(("deleted".into(), PyValue::Bool(true))),
    }
    v.extend(o.extra.iter().cloned()); // #13516
    PyValue::Dict(v)
}

fn digits(v: Option<&str>) -> Option<i64> {
    v.filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|t| t.parse().ok())
}

/// The ETag's content type for every list body.
const JSON: &str = "application/json; charset=utf-8";

/// Why: `GET /api/<coll>`, the page's per-view poll (#13585: its cost must
/// follow the view, not the collection).
/// What: answers from [`super::view_memo::ViewMemo`] while the collection's
/// list-memo generation is unchanged (a 304 on a matching ETag, else the
/// memoised body), without reading a doc or building the body. Otherwise
/// reads the shared list, filters, annotates the items, builds the body and
/// ETag, and memoises them under the generation the docs came from; a read
/// or annotate failure returns before anything is memoised.
/// Test: `a_matching_etag_is_a_304_without_building_the_body`,
/// `repeated_history_polls_build_the_body_once`,
/// `a_failed_rebuild_never_answers_from_the_old_entry`.
fn list(cx: &mut Ctx, coll: &str) -> Res {
    let q = cx.query.clone();
    // #13585: the ETag hashes the sorted pairs (the oracle's text, made
    // unambiguous); the memo key is the raw query as received, since the
    // value order within a key picks `first()`.
    let pairs = super::view_memo::query_basis(&q);
    let key = format!("{coll}?{}", super::url::split_target(&cx.conn.req.target).1);
    // #13585: the items body reads the project mapping too; its stat is part
    // of the key, taken before the build. Unknown inputs: no memo.
    let inputs = match coll {
        "items" => cx
            .st
            .views
            .annotate_inputs()
            .map(|p| super::view_memo::stamps(&p)),
        _ => Some(Vec::new()),
    };
    // #13585: the early ETag check: no doc read, no body built.
    let now = cx.st.store.memo_now_ns();
    if let Some(inputs) = &inputs
        && let Some(g) = cx.st.store.list_generation(&s(coll))?
        && let Some(hit) = cx.st.view_memo.get(&key, g, inputs, now)
    {
        return cx.send_validated(hit.body.to_vec(), &hit.etag, JSON);
    }
    let order_by = first(&q, "order_by");
    let desc = first(&q, "dir").unwrap_or("asc") == "desc";
    let status = first(&q, "status").map(s);
    // #13585: the shared read (`list_docs(..., shared=True)`), as the prototype's
    // handler, with the generation its docs came from.
    let (mut docs, generation) = cx.st.store.list_docs_shared_gen(
        &s(coll),
        status.as_ref(),
        order_by,
        desc,
        digits(first(&q, "limit")),
    )?;
    let items = coll == "items";
    if items && first(&q, "open") == Some("1") {
        docs.retain(|d| is_open_item(&d.data));
    }
    let view = if items {
        first(&q, "view").unwrap_or("")
    } else {
        ""
    };
    if !view.is_empty() && view != "history" && !ITEM_VIEWS.iter().any(|(v, _)| *v == view) {
        return cx.err(
            400,
            "bad_request",
            "view must be decisions, blockers, tasks or history",
        );
    }
    if !view.is_empty() {
        docs.retain(|d| in_item_view(&d.data, &d.id, view));
    }
    if items && !q.iter().any(|(k, _)| k == "selftest") {
        docs.retain(|d| {
            // `str(d.get("title") or "")`: a non-string title is its `str()`.
            let t = match get(&d.data, "title") {
                Some(v) if crate::pyval::truthy(v) => crate::pyval::py_str(v).to_lowercase(),
                _ => String::new(),
            };
            !(get(&d.data, "selftest") == Some(&PyValue::Bool(true))
                || t.starts_with("selftest canary"))
        });
    }
    let mut rev = rev_of(docs.iter().map(|d| (d.id.as_str(), int_text(&d.version))));
    let mut list = PyValue::List(docs.iter().map(|d| doc_value(d)).collect());
    let mut keep = true;
    if items {
        let text = cx.st.views.annotate_items(dumps(&list, None, true))?;
        list = crate::pyjson_load::loads(&text).map_err(|e| RouteError::Internal(e.py_str()))?;
        let field = |k: &str| match &list {
            PyValue::List(ds) => ds
                .iter()
                .map(|d| {
                    get(d, "data")
                        .and_then(|x| get(x, k))
                        .cloned()
                        .unwrap_or(PyValue::Null)
                })
                .collect(),
            _ => Vec::new(),
        };
        let mv: Vec<PyValue> = field("movement");
        keep = super::view_memo::memoisable(&docs, &mv);
        let mut basis = rev + &dumps(&PyValue::List(field("project")), None, true);
        if mv.iter().any(crate::pyval::truthy) {
            basis += &dumps(&PyValue::List(mv), None, true);
        }
        rev = crate::sha1::sha1_hex(basis.as_bytes());
    }
    let body = dumps(
        &PyValue::Dict(vec![("docs".into(), list), ("rev".into(), s(&rev))]),
        None,
        true,
    );
    let tag = crate::sha1::sha1_hex(format!("{rev}?{pairs}").as_bytes());
    let etag = format!("\"{}\"", &tag[..20]);
    if let (Some(generation), Some(inputs)) = (generation.filter(|_| keep), inputs) {
        // #13585: only a body built whole, under the generation its docs had.
        let entry = super::view_memo::Entry {
            generation,
            built: now,
            inputs,
            etag: etag.clone(),
            body: body.as_bytes().into(),
        };
        cx.st.view_memo.put(key, entry);
    }
    cx.send_validated(body.into_bytes(), &etag, JSON)
}

/// `_api(parts, q)`.
pub(crate) fn api(cx: &mut Ctx, parts: &[String]) -> Res {
    let m = cx.method().to_owned();
    let p: Vec<&str> = parts.iter().map(String::as_str).collect();
    let actor = cx.actor();
    match (p.as_slice(), m.as_str()) {
        (["user"], "GET") => {
            let name = match cx.st.store.get(&s("meta"), &s("state")) {
                Ok(d) => match get(&d.data, "owner_name") {
                    Some(v) if crate::pyval::truthy(v) => v.clone(),
                    _ => s(&cx.st.opts.owner_fallback),
                },
                Err(crate::dashboard::store::py::PyStoreError::NotFound(_)) => {
                    s(&cx.st.opts.owner_fallback)
                }
                Err(e) => return Err(e.into()),
            };
            let v = PyValue::Dict(vec![
                ("id".into(), s("local")),
                ("name".into(), name),
                ("can_write".into(), PyValue::Bool(true)),
            ]);
            return cx.send_value(200, &v);
        }
        (["media-archive", id], "POST") => {
            if !cx.st.opts.architect() {
                return cx.err(404, "not_found", "no such path");
            }
            let body = cx.st.views.archive_media(id)?;
            return cx.send_json(200, &body);
        }
        (["updates", "check"], "POST") => {
            let b = cx.body()?;
            let id = match get(&b, "id") {
                Some(v) if crate::pyval::truthy(v) => crate::pyval::py_str(v),
                _ => String::new(),
            };
            cx.st.store.get(&s("items"), &s(&id))?;
            let res = crate::pyjson_load::loads(&cx.st.views.check_updates(&id)?)
                .map_err(|e| RouteError::Internal(e.py_str()))?;
            let pick = |k: &str| {
                get(&res, k)
                    .cloned()
                    .ok_or_else(|| RouteError::Internal(format!("KeyError: {k}")))
            };
            let doc = doc_value(&cx.st.store.get(&s("items"), &s(&id))?);
            let v = PyValue::Dict(vec![
                ("added".into(), pick("added")?),
                ("pending".into(), pick("pending")?),
                ("errors".into(), pick("errors")?),
                ("doc".into(), doc),
            ]);
            return cx.send_value(200, &v);
        }
        (["batch"], "POST") => {
            let b = cx.body()?;
            let ops = get(&b, "ops").cloned().unwrap_or(PyValue::Null);
            let res = cx.st.store.batch(&ops, Some(&actor))?;
            let v = PyValue::Dict(vec![(
                "results".into(),
                PyValue::List(res.iter().map(op_value).collect()),
            )]);
            return cx.send_value(200, &v);
        }
        ([coll], "GET") => return list(cx, coll),
        ([coll], "POST") => {
            let b = cx.body()?;
            let r = cx.st.store.add(&s(coll), get(&b, "data"), Some(&actor))?;
            return cx.send_value(201, &op_value(&r));
        }
        ([coll, id], "GET") => {
            let d = cx.st.store.get(&s(coll), &s(id))?;
            return cx.send_value(200, &doc_value(&d));
        }
        ([coll, id], "PUT" | "PATCH") => {
            let b = cx.body()?;
            let (data, iv) = (get(&b, "data"), get(&b, "if_version"));
            let r = if m == "PUT" {
                cx.st.store.set(&s(coll), &s(id), data, iv, Some(&actor))?
            } else {
                cx.st
                    .store
                    .update(&s(coll), &s(id), data, iv, Some(&actor))?
            };
            return cx.send_value(200, &op_value(&r));
        }
        ([coll, id], "DELETE") => {
            let iv = digits(first(&cx.query, "if_version")).map(|n| PyValue::Int(PyInt::Small(n)));
            let r = cx
                .st
                .store
                .delete(&s(coll), &s(id), iv.as_ref(), Some(&actor))?;
            return cx.send_value(200, &op_value(&r));
        }
        _ => {}
    }
    cx.err(
        405,
        "method_not_allowed",
        &format!("{m} {} not supported", parts.join("/")),
    )
}

/// `_attach(rest, q)`: `GET /api/attach/<item>/<name>` and `POST /api/attach/<item>?name=`.
pub(crate) fn attach(cx: &mut Ctx, rest: &[String]) -> Res {
    let m = cx.method().to_owned();
    if matches!(m.as_str(), "GET" | "HEAD") && rest.len() == 2 {
        let name = unquote(&rest[1]);
        let a = cx.st.views.attachment(&rest[0], &name)?;
        cx.csp = Some("default-src 'none'; sandbox".into());
        if !a.inline {
            cx.extra = vec![(
                "Content-Disposition",
                format!("attachment; filename=\"{name}\""),
            )];
        }
        let ctype = if a.inline {
            a.ctype.clone()
        } else {
            "application/octet-stream".into()
        };
        return cx.send(200, a.data, &ctype, "private, max-age=60", None);
    }
    if m != "POST" || rest.len() != 1 {
        return cx.err(
            405,
            "method_not_allowed",
            "POST /api/attach/<item id>?name=<file>",
        );
    }
    let n = cx
        .content_length("")
        .ok_or_else(|| store_error("bad Content-Length"))?;
    let max = cx.st.views.attach_max_bytes();
    if n as u64 > max {
        return cx.err(
            413,
            "too_large",
            &format!("file is {n} bytes; the limit is {max}"),
        );
    }
    let name = first(&cx.query, "name").unwrap_or("").to_owned();
    let body = cx.conn.read_body(n)?;
    let actor = cx.actor();
    let out = cx.st.views.attach_upload(&rest[0], &name, &body, &actor)?;
    cx.send_json(201, &out)
}
