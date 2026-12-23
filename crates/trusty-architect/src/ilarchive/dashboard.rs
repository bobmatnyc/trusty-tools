//! `il-archive.py dashboard retire|prune` (#12294 W3e-2).
//!
//! Why: done dashboard items leave the store only after their memory note is written.
//! What: [`prune_candidates`] (closed at least N days ago, every dependency
//! done or gone), the retire pick ([`crate::dashboard::pyderive::ids`]),
//! and [`archive_and_delete`]: group by palace, write each note, then
//! delete that note's items at their version.
//! Test: `ilarchive_goldens_replay_against_the_port` (`dashboard-*` cases),
//! `an_item_whose_note_failed_is_never_deleted`.

use std::collections::BTreeSet;

use super::{
    ArchiveError, Memory, Palaces, batch_counted, one_line, palace_for_session, write_note,
};
use crate::dashboard::pyderive::ids::{self as rules, ID_COLLECTIONS, Retire};
use crate::dashboard::pyderive::{PySnap, ts};
use crate::dashboard::pyids::snapshot;
use crate::dashboard::store::py::{PyStore, PyStoreError};
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::{get, py_str, truthy};
use crate::tasks::store_read::PyDoc;

/// The statuses `dashboard prune` takes (`CLOSED`).
const CLOSED: [&str; 3] = ["done", "cancelled", "wont_do"];

/// One run's output streams.
#[derive(Default)]
pub(crate) struct Streams {
    pub(crate) out: String,
    pub(crate) err: String,
}

impl Streams {
    pub(crate) fn line(&mut self, s: &str) {
        self.out.push_str(s);
        self.out.push('\n');
    }
}

/// One palace's items: the palace, how each session mapped to it, the entries.
type Group<'a> = (String, BTreeSet<String>, Vec<&'a (String, PyDoc)>);

/// `_d(doc)`: the data when it is a dict, else `{}`.
fn data(doc: &PyDoc) -> PyValue {
    match &doc.data {
        d @ PyValue::Dict(_) => d.clone(),
        _ => PyValue::Dict(Vec::new()),
    }
}

/// `closed_at(d)`: `_ts` of the first truthy of `done_at`, `cancelled_at`,
/// `wont_do.at`, `updated`, else `created` as it is; Unix microseconds.
fn closed_at(d: &PyValue) -> Option<i64> {
    let wd = get(d, "wont_do").filter(|v| matches!(v, PyValue::Dict(_)));
    let cands = [
        get(d, "done_at"),
        get(d, "cancelled_at"),
        wd.and_then(|w| get(w, "at")),
        get(d, "updated"),
    ];
    let pick = cands
        .into_iter()
        .find(|v| v.is_some_and(truthy))
        .unwrap_or_else(|| get(d, "created"));
    ts(pick).map(|t| t.utc)
}

/// `prune_candidates(snap, days, now)`, sorted by id.
///
/// # Errors
/// `TypeError` where the script's dict lookup raises (a list or dict dependency).
fn prune_candidates(items: &[PyDoc], cutoff_us: i64) -> Result<Vec<(String, PyDoc)>, ArchiveError> {
    let status: Vec<(&str, PyValue)> = items
        .iter()
        .map(|doc| {
            (
                doc.id.as_str(),
                get(&data(doc), "status").cloned().unwrap_or(PyValue::Null),
            )
        })
        .collect();
    let is_done = |x: &PyValue| -> Result<bool, ArchiveError> {
        match x {
            PyValue::Str(id) => Ok(status
                .iter()
                .rev()
                .find(|(k, _)| k == id)
                .is_none_or(|(_, s)| matches!(s, PyValue::Str(v) if v == "done"))),
            PyValue::List(_) | PyValue::Dict(_) => Err(ArchiveError::Other(
                "TypeError: unhashable dependency in depends_on".into(),
            )),
            // A number, bool or null is never a stored id: it reads as gone.
            _ => Ok(true),
        }
    };
    let mut out = Vec::new();
    for doc in items {
        let d = data(doc);
        let closed =
            matches!(get(&d, "status"), Some(PyValue::Str(s)) if CLOSED.contains(&s.as_str()));
        let Some(when) = closed_at(&d) else { continue };
        if !closed || when > cutoff_us {
            continue;
        }
        let deps = [get(&d, "depends_on"), get(&d, "depends-on")]
            .into_iter()
            .find(|v| v.is_some_and(truthy))
            .flatten();
        let all_done = match deps {
            None => true,
            Some(PyValue::List(l)) => {
                let mut ok = true;
                for x in l {
                    ok &= is_done(x)?;
                }
                ok
            }
            Some(one) => is_done(one)?,
        };
        if all_done {
            out.push(("items".to_owned(), doc.clone()));
        }
    }
    out.sort_by(|a, b| a.1.id.cmp(&b.1.id));
    Ok(out)
}

/// `dash_line(doc)`: `<id> <created date> | <session> | <title> | answer: .. | outcome: ..`.
fn dash_line(doc: &PyDoc) -> String {
    let d = &doc.data;
    let created = match get(d, "created") {
        Some(v) if truthy(v) => py_str(v).chars().take(10).collect(),
        _ => String::new(),
    };
    let created = if created.is_empty() {
        "?".to_owned()
    } else {
        created
    };
    let or_dash = |s: String| if s.is_empty() { "-".to_owned() } else { s };
    [
        format!("{} {created}", doc.id),
        or_dash(one_line(get(d, "session"))),
        one_line(get(d, "title")),
        format!("answer: {}", or_dash(one_line(get(d, "answer")))),
        format!("outcome: {}", or_dash(one_line(get(d, "outcome")))),
    ]
    .join(" | ")
}

/// What one dashboard run needs.
pub(crate) struct Run<'a> {
    pub(crate) store: &'a PyStore,
    pub(crate) palaces: &'a Palaces<'a>,
    pub(crate) memory: &'a Memory<'a>,
    pub(crate) home: &'a str,
    pub(crate) dry_run: bool,
    pub(crate) date: String,
}

/// `archive_and_delete(...)`: memory first, delete second, per palace and per note.
///
/// # Errors
/// A palace file that cannot be read (#12294), or a store error the script
/// does not catch (an `OSError`): the exit-1 line.
pub(crate) fn archive_and_delete(
    r: &Run<'_>,
    entries: &[(String, PyDoc)],
    kind: &str,
    label: &str,
    s: &mut Streams,
) -> Result<i32, ArchiveError> {
    let ids: Vec<&str> = entries.iter().map(|(_, d)| d.id.as_str()).collect();
    let verb = if r.dry_run {
        "dry-run: would archive"
    } else {
        "archiving"
    };
    let shown = if ids.is_empty() {
        "-".to_owned()
    } else {
        ids.join(", ")
    };
    s.line(&format!("{verb} {label}: {} items: {shown}", ids.len()));
    if entries.is_empty() {
        return Ok(0);
    }
    let mut groups: Vec<Group<'_>> = Vec::new();
    for e in entries {
        let (palace, how) = palace_for_session(
            get(&data(&e.1), "session"),
            &r.palaces.projects_dir,
            r.home,
            r.palaces.architect,
        )?;
        match groups.iter_mut().find(|g| g.0 == palace) {
            Some(g) => {
                g.1.insert(how);
                g.2.push(e);
            }
            None => groups.push((palace, BTreeSet::from([how]), vec![e])),
        }
    }
    let tags: Vec<String> = ["archive", "dashboard", kind, &r.date]
        .map(str::to_owned)
        .into();
    let (mut deleted, mut failed) = (Vec::new(), Vec::new());
    for (palace, how, group) in &groups {
        let lines: Vec<String> = group.iter().map(|(_, d)| dash_line(d)).collect();
        let bodies = batch_counted(&lines, super::NOTE_MAX);
        let how = how.iter().cloned().collect::<Vec<_>>().join("; ");
        s.line(&format!(
            "palace {palace} (mapping: {how}): {} items in {} notes",
            group.len(),
            bodies.len()
        ));
        if r.dry_run {
            continue;
        }
        let mut pos = 0;
        for (body, n) in &bodies {
            // #12294: departure: slice by item count; a line break in `created` must not widen the chunk.
            let n = *n;
            let chunk = &group[pos.min(group.len())..(pos + n).min(group.len())];
            pos += n;
            let drawer = match write_note(r.memory, body, palace, &tags) {
                Ok(d) => d,
                Err(ArchiveError::Memory(e)) => {
                    let ids: Vec<&str> = chunk.iter().map(|(_, d)| d.id.as_str()).collect();
                    s.err.push_str(&format!(
                        "error: {e}; nothing deleted for {}\n",
                        ids.join(", ")
                    ));
                    return Ok(1);
                }
                Err(other) => return Err(other),
            };
            let cli = if drawer.is_empty() { "-" } else { &drawer };
            s.line(&format!(
                "note written palace={palace} items={} cli={cli}",
                chunk.len()
            ));
            for (coll, doc) in chunk {
                let version =
                    PyValue::Int(PyInt::Small(i64::try_from(doc.version).unwrap_or(i64::MAX)));
                let id = PyValue::Str(doc.id.clone());
                match r
                    .store
                    .delete(&PyValue::Str(coll.clone()), &id, Some(&version), None)
                {
                    Ok(_) => deleted.push(doc.id.clone()),
                    Err(e) => match e.http() {
                        Some((_, code)) => failed.push((doc.id.clone(), format!("{code}: {e}"))),
                        None => return Err(store_error(&e)),
                    },
                }
            }
        }
    }
    if r.dry_run {
        return Ok(0);
    }
    let shown = if deleted.is_empty() {
        "-".to_owned()
    } else {
        deleted.join(", ")
    };
    s.line(&format!("deleted {}: {shown}", deleted.len()));
    for (i, msg) in &failed {
        s.err.push_str(&format!("kept {i}: {msg}\n"));
    }
    Ok(i32::from(!failed.is_empty()))
}

/// An uncaught store error as one line.
pub(crate) fn store_error(e: &PyStoreError) -> ArchiveError {
    ArchiveError::Other(format!("{}: {e}", e.class()))
}

/// The entries of `dashboard retire`: the retire rule's ids across [`ID_COLLECTIONS`], by id.
pub(crate) fn retire_entries(
    store: &PyStore,
    prefix: &str,
    keep_free: i64,
    now: f64,
    clock: &dyn crate::Clock,
) -> Result<Vec<(String, PyDoc)>, ArchiveError> {
    let snap: PySnap = snapshot(store).map_err(|e| store_error(&e))?;
    let r = Retire {
        keep_free,
        age_days: None,
        now: Some(now),
    };
    let want: BTreeSet<String> = rules::retire_candidates(&snap, prefix, r, clock)
        .into_iter()
        .collect();
    let mut out: Vec<(String, PyDoc)> = Vec::new();
    for c in ID_COLLECTIONS {
        for doc in snap.get(c).map_or(&[][..], Vec::as_slice) {
            if want.contains(&doc.id) {
                out.push((c.to_owned(), doc.clone()));
            }
        }
    }
    out.sort_by(|a, b| a.1.id.cmp(&b.1.id));
    Ok(out)
}

/// The entries of `dashboard prune`.
pub(crate) fn prune_entries(
    store: &PyStore,
    cutoff_us: i64,
) -> Result<Vec<(String, PyDoc)>, ArchiveError> {
    let snap =
        crate::dashboard::pyids::snapshot_of(store, &["items"]).map_err(|e| store_error(&e))?;
    prune_candidates(snap.get("items").map_or(&[][..], Vec::as_slice), cutoff_us)
}
