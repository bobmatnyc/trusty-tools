//! The [`LiveViews`] calls that need more than one line: the pane capture,
//! the Tasks and Visualize views, media resolution and the attachment calls.
//!
//! Why: each maps one `dashboard-serve.py` view call onto the ported view
//! function, its inputs and its error, as `Handler` did.
//! What: a view exception is [`ViewError::Failed`] (500); a store or
//! attachment refusal keeps its own status and code ([`attach_err`]).
//! [`SwrViz`] adapts the server's [`DiskSwr`] to [`viz::VizCache`].
//! Test: `live_views_match_the_view_goldens` (tests/dashboard_live_views_parity.rs).
// #12717: PR1.

use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};

use super::{LiveViews, failed};
use crate::dashboard::pyattach::{AttachError, Upload};
use crate::dashboard::serve::seam::{Attachment, PaneOutcome, ViewError};
use crate::dashboard::serve::{Compute, DiskSwr};
use crate::dashboard::store::py::PyStoreError;
use crate::dashboard::views::pane::{Capture, capture};
use crate::dashboard::views::tasks::{self, TasksInputs};
use crate::dashboard::views::viz::{self, VizCompute, VizInputs};
use crate::dashboard::views::{ViewsError, media};
use crate::pyjson_load::{PyInt, PyValue};

/// `json.dumps(v)`.
fn dumps(v: &PyValue) -> String {
    crate::pyval::dumps(v, None, true)
}

/// `dashboard_pane.capture(session, lines)`: `("ok", payload)` is the
/// payload's JSON, the other outcomes the route's 404 and 503.
pub(super) fn pane(
    v: &LiveViews,
    session: &str,
    lines: Option<&str>,
) -> Result<PaneOutcome, ViewError> {
    let run = |args: &[&str]| (v.src.pane_tmux)(args);
    let now = || v.now();
    let got = capture(session, lines, &run, &now, &v.pane_cache, true).map_err(|e| failed(&e))?;
    match got {
        Capture::NotFound => Ok(PaneOutcome::NotFound),
        Capture::Unavailable(m) => Ok(PaneOutcome::Unavailable(m.to_owned())),
        ok @ Capture::Ok(_) => {
            // `to_json` is `json.dumps((status, payload))`; the route sends the payload.
            match crate::pyjson_load::loads(&ok.to_json()) {
                Ok(PyValue::List(mut pair)) if pair.len() == 2 => {
                    Ok(PaneOutcome::Body(dumps(&pair.remove(1))))
                }
                _ => Err(ViewError::Failed("pane capture: malformed answer".into())),
            }
        }
    }
}

/// The Tasks view's inputs (`store, architect_il, inbox, db`).
fn tasks_inputs(v: &LiveViews) -> TasksInputs {
    TasksInputs {
        store: Arc::clone(&v.src.docs),
        il_dir: v.src.architect_il.clone(),
        inbox: v.inbox.clone(),
        db: v.src.tasks_db.clone(),
        repos_root: v.src.repos_root.clone(),
        architect_root: v.src.architect_root.to_string_lossy().into_owned(),
    }
}

/// `dashboard_tasks.build(..., time.time(), days, db=...)`.
pub(super) fn tasks(v: &LiveViews, days: i64) -> Result<String, ViewError> {
    tasks::build(&tasks_inputs(v), v.now(), days).map_err(|e| failed(&e))
}

/// `dashboard_tasks.stream(..., since, time.time(), db=...)` with the
/// server's column-title cache.
pub(super) fn tasks_stream(v: &LiveViews, since: Option<f64>) -> Result<String, ViewError> {
    let inp = tasks_inputs(v);
    let now = v.now();
    let mut titles = v.titles.lock().unwrap_or_else(PoisonError::into_inner);
    tasks::stream(&inp, &mut titles, since, now).map_err(|e| failed(&e))
}

/// `dashboard_viz.cached(server.viz_cache, ..., time.time(), days)`.
pub(super) fn viz(v: &LiveViews, cache: &DiskSwr, days: i64) -> Result<String, ViewError> {
    let registry = Arc::clone(&v.src.registry);
    let clock = Arc::clone(&v.src.clock);
    let inp = Arc::new(VizInputs {
        store: Arc::clone(&v.src.docs),
        token_file: v.src.token_file.clone(),
        projects: v.project_pairs(),
        il_schedule: v.src.il_schedule.to_string_lossy().into_owned(),
        architect_il: Some(v.src.architect_il.to_string_lossy().into_owned()),
        architect_session: v.src.architect_session.clone(),
        registry: Arc::new(move || registry().map_err(|e| e.to_string())),
        projects_root: v.src.repos_root.to_string_lossy().into_owned(),
        clock: Arc::new(move || clock.now_unix()),
    });
    viz::cached(&SwrViz(cache), inp, days, false).map_err(|e| failed(&e))
}

/// [`DiskSwr`] as the viz view's cache: the cursor and payload cross as JSON text.
struct SwrViz<'a>(&'a DiskSwr);

fn parse(text: &str) -> Result<PyValue, String> {
    crate::pyjson_load::loads(text).map_err(|e| e.py_str())
}

impl viz::VizCache for SwrViz<'_> {
    fn get(
        &self,
        name: &str,
        schema: i64,
        compute: VizCompute,
        wait: bool,
    ) -> Result<String, ViewsError> {
        let c: Compute = Arc::new(
            move |prev: Option<(PyValue, PyValue)>| -> Result<(PyValue, PyValue), String> {
                let cursor = prev.map(|(_, c)| dumps(&c));
                let (payload, cursor) = compute(cursor).map_err(|e| e.to_string())?;
                Ok((parse(&payload)?, parse(&cursor)?))
            },
        );
        let schema = PyValue::Int(PyInt::Small(schema));
        self.0
            .get(name, &schema, c, wait, None)
            .map(|out| dumps(&out))
            .map_err(|m| ViewsError {
                class: "RuntimeError".into(),
                message: m,
            })
    }
}

/// `dashboard_media.resolve_media(projects, project, segs, _denied)` and
/// `MEDIA_TYPES[splitext(real)[1].lower()]`.
pub(super) fn resolve_media(
    v: &LiveViews,
    project: &str,
    segs: &[String],
) -> Option<(PathBuf, String)> {
    let denied = crate::dashboard::serve::reader::denied;
    let real = media::resolve_media(
        &v.project_pairs(),
        project,
        segs,
        &denied,
        false,
        &v.src.archive_root,
    )?;
    let ext = Path::new(&real)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))?;
    let ctype = media::media_type(&ext)?;
    Some((PathBuf::from(real), ctype.to_owned()))
}

/// An attachment exception as the route answers it: a store error keeps
/// its status and code, `TooLarge` is 413, anything else 500.
fn attach_err(e: AttachError) -> ViewError {
    match e {
        AttachError::Store(e) => store_err(&e),
        AttachError::TooLarge(m) => ViewError::Store {
            status: 413,
            code: "too_large".into(),
            message: m,
        },
        AttachError::Raise(m) => ViewError::Failed(m),
    }
}

/// A `ds.StoreError` (its status and code) or another exception (500).
fn store_err(e: &PyStoreError) -> ViewError {
    match e.http() {
        Some((status, code)) => ViewError::Store {
            status,
            code: code.to_owned(),
            message: e.to_string(),
        },
        None => ViewError::Failed(format!("{}: {e}", e.class())),
    }
}

/// `dashboard_attach.serve_file(store, item, name)`.
pub(super) fn attachment(v: &LiveViews, item: &str, name: &str) -> Result<Attachment, ViewError> {
    let env = |k: &str| (v.src.env)(k);
    let (data, ctype, inline) =
        crate::dashboard::pyattach::serve_file(v.items.as_ref(), item, name, &env)
            .map_err(attach_err)?;
    Ok(Attachment {
        data,
        ctype: ctype.to_owned(),
        inline,
    })
}

/// `dashboard_attach.handle_upload(store, item, name, body, n, il_schedule,
/// architect_il, root, actor=...)`; `root` is the store root in session mode only.
pub(super) fn attach_upload(
    v: &LiveViews,
    item: &str,
    name: &str,
    body: &[u8],
    actor: &str,
) -> Result<String, ViewError> {
    let env = |k: &str| (v.src.env)(k);
    let cwd = std::env::current_dir().unwrap_or_default();
    let architect_il = v.src.architect_il.to_string_lossy().into_owned();
    let store_root = (!v.architect).then(|| v.items.root.clone());
    let mut reader: &[u8] = body;
    let upload = Upload {
        item_id: item,
        raw_name: Some(name),
        body: &mut reader,
        length: i64::try_from(body.len()).unwrap_or(i64::MAX),
        schedule: &v.src.il_schedule,
        architect_il: &architect_il,
        store_root: store_root.as_deref(),
        actor: Some(actor),
        env: &env,
        cwd: &cwd,
    };
    crate::dashboard::pyattach::handle_upload(v.items.as_ref(), upload)
        .map(|out| dumps(&out))
        .map_err(attach_err)
}
