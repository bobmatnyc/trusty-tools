//! The items list's computed annotations at the cost `dashboard-serve.py`
//! pays since #12717: `annotate_movement`, `_steps_for` and
//! `annotate_messages`.
//!
//! Why: the decisions, blockers and history views carry no open task, yet
//! the server read every step-progress doc and scanned seven days of `msgs`
//! for each poll; three polls in one bucket scanned three times (#12717).
//! What: [`Annotator::annotate_items`] reads step progress for the open task
//! ids of the list only ([`StepReader`]), runs [`Movement::annotate`] only
//! when the list has an open task (its stamp read is a `tasks.db` child),
//! scans messages ([`MessageReader`]) only when an item carries a movement,
//! sharing one scan per 30 s bucket and id set, and ends with
//! `annotate_stale`. A reader error is returned, never an unannotated list.
//! Test: `decisions_view_reads_nothing`, `tasks_view_reads_open_steps_only`,
//! `one_messages_scan_per_bucket`, `concurrent_calls_share_one_scan`,
//! `reader_errors_fail_closed` (annotate_tests.rs),
//! `production_decisions_view_never_enters_movement`,
//! `decisions_poll_adds_no_tasks_db_read` (annotated_tests.rs).
// #12717: step 2, the annotate cost module; `serve::annotated` wires it (step 4).

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use serde_json::Value;

use super::api::doc_value;
use crate::dashboard::pydb::set;
use crate::dashboard::pyupdates::annotate_stale;
use crate::dashboard::store::py::PyDocOut;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{dumps, get};
use crate::tasks::track::annotate::{BUCKET_S, CLOSED_STATUSES, Movement};
use crate::tasks::track::token_ledger::TokenLedger;

/// A reader's failure, carried as its message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ReadError(pub String);

/// Why the items list could not be annotated.
#[derive(Debug, thiserror::Error)]
pub enum AnnotateError {
    /// The step-progress read of one open task failed.
    #[error("step progress for {id}: {source}")]
    Steps {
        /// The task item id.
        id: String,
        /// The reader's error.
        source: ReadError,
    },
    /// The messages scan failed.
    #[error("message activity: {0}")]
    Messages(ReadError),
    /// `Movement::annotate` failed (its `on_adjust` append).
    #[error("movement: {0}")]
    Movement(#[from] std::io::Error),
    /// The list or a reader's answer is not the expected JSON.
    #[error("bad json: {0}")]
    Json(String),
}

/// `store.get("step_progress", id)["data"]` for one open task.
pub trait StepReader: Send + Sync {
    /// The step-progress data of `id`; `Ok(None)` is `NotFound`.
    ///
    /// # Errors
    /// The read failed for any other reason.
    fn step_progress(&self, id: &str) -> Result<Option<Value>, ReadError>;
}

/// `dashboard_tasks.activity(ids, now, db)`: the seven-day `msgs` scan.
pub trait MessageReader: Send + Sync {
    /// The `{item id: activity}` JSON object of `items` at `now`.
    ///
    /// # Errors
    /// The scan failed.
    fn activity(&self, items: &[(String, BTreeSet<String>)], now: f64)
    -> Result<String, ReadError>;
}

/// [`MessageReader`] over a `tasks.db`, through
/// [`crate::dashboard::views::activity::activity`].
#[derive(Debug, Clone)]
pub struct MsgsDb(pub PathBuf);

impl MessageReader for MsgsDb {
    fn activity(
        &self,
        items: &[(String, BTreeSet<String>)],
        now: f64,
    ) -> Result<String, ReadError> {
        crate::dashboard::views::activity::activity(items, now, &self.0)
            .map_err(|e| ReadError(format!("{}: {}", e.class, e.message)))
    }
}

/// The messages cache key: the 30 s bucket and the sorted `{id: ids}`.
type MsgKey = (i64, Vec<(String, BTreeSet<String>)>);

/// The readers and the per-bucket messages cache of one server.
pub struct Annotator<S, M> {
    steps: S,
    messages: M,
    /// `(_msg_key, _msg_val)`, under `_msg_lock`: held across the scan so
    /// concurrent calls in one bucket share it.
    msg_cache: Mutex<Option<(MsgKey, PyValue)>>,
}

impl<S: StepReader, M: MessageReader> Annotator<S, M> {
    /// An annotator over `steps` and `messages` with an empty cache.
    pub fn new(steps: S, messages: M) -> Self {
        Self {
            steps,
            messages,
            msg_cache: Mutex::new(None),
        }
    }

    /// Why: the items API's `annotate_movement`, at the #12717 cost: no
    /// reader runs for a list without open tasks, and one messages scan
    /// serves every call in a bucket.
    /// What: `docs` is the dumped `[{id, version, data}]` list; returns it
    /// dumped again with `data.movement` (and `movement.messages`) on each
    /// open task and the `note_stale` marks. `now` is the clock reading for
    /// both the movement and the messages bucket. A list with no open task
    /// never enters `movement`, so it leaves its cache as it was.
    /// Test: `tasks_view_reads_open_steps_only`, `one_messages_scan_per_bucket`,
    /// `reader_errors_fail_closed`, `decisions_poll_adds_no_tasks_db_read`.
    ///
    /// # Errors
    /// Either reader failed, `movement` failed, or `docs` is not a list of
    /// documents. The script logged and served the list unannotated; this
    /// port fails closed (#12717).
    pub fn annotate_items(
        &self,
        movement: &mut Movement,
        docs: &str,
        now: f64,
        tokens: Option<&TokenLedger>,
    ) -> Result<String, AnnotateError> {
        let bad = |what: &str| AnnotateError::Json(what.to_owned());
        let mut list = match loads(docs).map_err(|e| AnnotateError::Json(e.py_str()))? {
            PyValue::List(l) => l,
            _ => return Err(bad("items are not a list")),
        };
        let values: Vec<Value> =
            serde_json::from_str(docs).map_err(|e| AnnotateError::Json(e.to_string()))?;
        let steps = self.steps_for(&values)?;
        // #12717: no open task, no movement. Skip `Movement::annotate`: its
        // stamp read spawns a `sqlite3` child on `tasks.db`, and this list
        // would evict the tasks view's entry from its one cache. Its answer
        // here is the docs unchanged.
        let moved = if values.iter().any(open_task) {
            movement.annotate(&values, &steps, Some(now), tokens)?
        } else {
            values
        };
        for (doc, out) in list.iter_mut().zip(&moved) {
            if let Some(m) = out.get("data").and_then(|d| d.get("movement")) {
                let m = to_py(m)?;
                let data = get(doc, "data").cloned().unwrap_or(PyValue::Null);
                *doc = set(doc, "data", set(&data, "movement", m));
            }
        }
        self.annotate_messages(&mut list, now)?;
        let docs = list.iter().map(doc_out).collect::<Result<Vec<_>, _>>()?;
        let out = annotate_stale(&docs).iter().map(doc_value).collect();
        Ok(dumps(&PyValue::List(out), None, true))
    }

    /// `_steps_for(docs)`: `{id: step_progress data}` of the open tasks only.
    fn steps_for(&self, docs: &[Value]) -> Result<BTreeMap<String, Value>, AnnotateError> {
        let mut out = BTreeMap::new();
        for d in docs {
            let Some(id) = d.get("id").and_then(Value::as_str) else {
                continue;
            };
            if open_task(d) {
                let found =
                    self.steps
                        .step_progress(id)
                        .map_err(|source| AnnotateError::Steps {
                            id: id.to_owned(),
                            source,
                        })?;
                if let Some(s) = found {
                    out.insert(id.to_owned(), s);
                }
            }
        }
        Ok(out)
    }

    /// `annotate_messages(docs)`: `movement.messages` on each item with a
    /// movement; no scan when none has one.
    fn annotate_messages(&self, list: &mut [PyValue], now: f64) -> Result<(), AnnotateError> {
        let mut items: Vec<(String, BTreeSet<String>)> = Vec::new();
        for d in list.iter() {
            let data = get(d, "data");
            if !matches!(
                data.and_then(|x| get(x, "movement")),
                Some(PyValue::Dict(_))
            ) {
                continue;
            }
            let id = id_of(d);
            let field = |k: &str| data.and_then(|x| get(x, k));
            let ids = [get(d, "id"), field("il"), field("task")]
                .into_iter()
                .filter_map(|v| match v {
                    Some(PyValue::Str(s)) if !s.is_empty() => Some(s.clone()),
                    _ => None,
                })
                .collect();
            match items.iter_mut().find(|(k, _)| *k == id) {
                Some(slot) => slot.1 = ids,
                None => items.push((id, ids)),
            }
        }
        if items.is_empty() {
            return Ok(());
        }
        let mut key_ids = items.clone();
        key_ids.sort();
        let key: MsgKey = ((now / BUCKET_S as f64).floor() as i64, key_ids);
        let act = {
            let mut cache = self
                .msg_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match cache.as_ref() {
                Some((k, v)) if *k == key => v.clone(),
                _ => {
                    let text = self
                        .messages
                        .activity(&items, now)
                        .map_err(AnnotateError::Messages)?;
                    let v = loads(&text).map_err(|e| AnnotateError::Json(e.py_str()))?;
                    *cache = Some((key, v.clone()));
                    v
                }
            }
        };
        for d in list.iter_mut() {
            let Some(a) = get(&act, &id_of(d)).cloned() else {
                continue;
            };
            let data = get(d, "data").cloned().unwrap_or(PyValue::Null);
            let Some(mv @ PyValue::Dict(_)) = get(&data, "movement").cloned() else {
                continue;
            };
            *d = set(d, "data", set(&data, "movement", set(&mv, "messages", a)));
        }
        Ok(())
    }
}

/// `Movement::annotate`'s open task: `data.kind == "task"` and a status
/// outside [`CLOSED_STATUSES`]; the only docs it annotates.
fn open_task(d: &Value) -> bool {
    let field = |k: &str| d.get("data").and_then(|x| x.get(k)).and_then(Value::as_str);
    field("kind") == Some("task") && !field("status").is_some_and(|s| CLOSED_STATUSES.contains(&s))
}

/// `d["id"]` as text (`""` when absent).
fn id_of(d: &PyValue) -> String {
    match get(d, "id") {
        Some(PyValue::Str(s)) => s.clone(),
        _ => String::new(),
    }
}

/// A `serde_json` value as Python's JSON types.
fn to_py(v: &Value) -> Result<PyValue, AnnotateError> {
    let text = serde_json::to_string(v).map_err(|e| AnnotateError::Json(e.to_string()))?;
    loads(&text).map_err(|e| AnnotateError::Json(e.py_str()))
}

/// One `{id, version, data}` dict as a store document.
fn doc_out(d: &PyValue) -> Result<PyDocOut, AnnotateError> {
    let (Some(PyValue::Str(id)), Some(PyValue::Int(version)), Some(data)) =
        (get(d, "id"), get(d, "version"), get(d, "data"))
    else {
        return Err(AnnotateError::Json(
            "item is not {id, version, data}".into(),
        ));
    };
    Ok(PyDocOut {
        id: id.clone(),
        version: version.clone(),
        data: data.clone(),
    })
}

#[cfg(test)]
#[path = "annotate_tests.rs"]
mod tests;
