//! `task_movement.Movement.annotate`: the computed `movement` object of
//! every open dashboard task.
//!
//! Why: the dashboard Tasks section shows each open task's movement from
//! task-id tracking, deterministically: the same inputs and `now` give the
//! same object (aq-T63).
//! What: [`movement_for`] (state from real stamped `tasks.db` events only;
//! counts, stage and the reported list from the work events; the token
//! block when a ledger is given) and [`Movement`] (`annotate` caches the
//! result until an event file, the ledger generation, a task doc, a step doc,
//! the stamp database or the 30 s bucket changes, and hands each new
//! checkpoint adjustment to `on_adjust` once; a failed `on_adjust` leaves the
//! rows unlogged and reaches the caller). The object is computed, never
//! stored.
//! Test: `movement_annotate_matches_python`,
//! `annotate_failed_adjust_stays_unlogged_and_retries` (tests/tasks_track_part2.rs).
// #12292: W3d1 part 2.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::budget::Adjustment;
use super::event_store::EventStore;
use super::events::{Event, incarnation_floor, is_truthy};
use super::item_fields::{ep, iso, item_events, reported_candidates};
use super::movement::{aliases, stage_of, state_of};
use super::spend::{ItemRef, TokenContext, closed_history, tokens_for};
use super::tag::is_il_id;
use super::token_ledger::TokenLedger;
use super::track_events::last_real_stamps;

/// Counted in `n_24h`.
pub const WINDOW_S: i64 = 24 * 3600;
/// Counted in `n_7d`.
pub const WEEK_S: i64 = 7 * 86400;
/// A dashboard id's events count from the item's creation less this.
pub const CREATED_GRACE_S: i64 = 3600;
/// Events this far in the future still count.
pub const FUTURE_SLACK_S: i64 = 3600;
/// The cache key's time bucket.
pub const BUCKET_S: i64 = 30;
/// Statuses that carry no movement.
pub const CLOSED_STATUSES: [&str; 3] = ["done", "cancelled", "wont_do"];

/// `FACTORY_STATE[state]`.
fn factory_state(s: &str) -> Option<&'static str> {
    match s {
        "waiting" => Some("quiet"),
        "moving" => Some("moving"),
        "overdue" => Some("stale"),
        _ => None,
    }
}

/// `movement_for(...)`: the movement object of one open dashboard task.
/// `stamps` is `{bare id: newest real stamped ts}`.
pub fn movement_for(
    item: ItemRef<'_>,
    store: &EventStore,
    now: i64,
    tctx: Option<&TokenContext<'_>>,
    sink: &mut Vec<Adjustment>,
    stamps: &BTreeMap<String, f64>,
) -> Value {
    let data = item.data;
    let ids = aliases(item.id, data);
    let created = ep(data.get("created"));
    let (mut events, mut floors): (Vec<Event>, BTreeMap<String, Option<i64>>) =
        (Vec::new(), BTreeMap::new());
    for a in &ids {
        let evs = store.events_for(a);
        let floor = if is_il_id(a) {
            incarnation_floor(&evs)
        } else {
            created.map(|c| c - CREATED_GRACE_S)
        };
        floors.insert(a.clone(), floor);
        events.extend(evs.into_iter().filter(|e| floor.is_none_or(|f| e.at >= f)));
    }
    let (mine, touches) = item_events(data, item.steps);
    events.extend(mine);
    events.retain(|e| e.at <= now + FUTURE_SLACK_S);
    events.sort_by(|a, b| (a.at, &a.kind).cmp(&(b.at, &b.kind)));
    let work = events;
    let last = work.last();
    let parked = data.get("parked").is_some_and(is_truthy);
    let (stage, _, days) = stage_of(&work, false);
    let cands = reported_candidates(data, &work, item.steps);
    let stamped: Vec<f64> = ids
        .iter()
        .filter_map(|a| stamps.get(a).copied())
        .filter(|t| *t <= (now + FUTURE_SLACK_S) as f64)
        .collect();
    let newest_stamp = stamped.iter().copied().reduce(f64::max);
    let mut state = state_of(newest_stamp, now, parked);
    if let Some(fs) = data
        .get("factory")
        .filter(|f| f.is_object())
        .and_then(|f| f.get("state"))
        .and_then(Value::as_str)
        .and_then(factory_state)
    {
        state = fs;
    }
    let reported = cands.first().map_or(
        Value::Null,
        |(at, pct, by)| json!({"pct": pct, "at": at.map(|t| iso(t as f64)), "by": by}),
    );
    let tokens = tctx.map_or(Value::Null, |t| tokens_for(item, &work, &floors, t, sink));
    json!({
        "state": state,
        "last_at": last.map(|e| iso(e.at as f64)),
        "last_kind": last.map(|e| e.kind.clone()),
        "stamp_at": newest_stamp.map(iso),
        "n_24h": work.iter().filter(|e| e.at > now - WINDOW_S).count(),
        "n_7d": work.iter().filter(|e| e.at > now - WEEK_S).count(),
        "note_at": touches.iter().max().map(|t| iso(*t as f64)),
        "stage": stage,
        "active_days": days,
        "reported": reported,
        "tokens": tokens,
        "ids": ids,
    })
}

/// `(mtime_ns, size)` of the stamp database and its WAL.
type StampSig = [Option<(i128, u64)>; 2];

/// The cache key: everything that changes the answer.
type Key = (
    u64,
    Option<u64>,
    i64,
    StampSig,
    Vec<(String, String)>,
    Vec<(String, String)>,
);

/// Each new checkpoint adjustment, once (`task_budget.append_log` in the server).
/// An `Err` leaves the rows unlogged: the next `annotate` offers them again.
// #12292: fallible, so a failed audit append does not advance the cursor.
pub type OnAdjust = Box<dyn FnMut(&[Adjustment]) -> std::io::Result<()> + Send>;

/// Annotates dashboard item docs with `data.movement`.
pub struct Movement {
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    /// The event reader.
    pub events: EventStore,
    events_db: PathBuf,
    shares: Box<dyn Fn() -> BTreeMap<String, (f64, f64)> + Send + Sync>,
    names: Box<dyn Fn() -> BTreeMap<String, String> + Send + Sync>,
    on_adjust: Option<OnAdjust>,
    logged: BTreeSet<(String, i64, u32)>,
    key: Option<Key>,
    cache: BTreeMap<String, Value>,
}

impl std::fmt::Debug for Movement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Movement")
            .field("events", &self.events)
            .field("events_db", &self.events_db)
            .field("cached", &self.cache.len())
            .finish_non_exhaustive()
    }
}

/// `(st_mtime_ns, st_size)` of one file.
fn sig(p: &std::path::Path) -> Option<(i128, u64)> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::metadata(p).ok()?;
    Some((
        i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        m.size(),
    ))
}

/// The injected readers `Movement` takes besides its event store.
pub struct MovementInputs {
    /// The `tasks.db` the stamps are read from (read-only).
    pub events_db: PathBuf,
    /// `{tmux session: (total units, unattributed units)}`.
    pub shares: Box<dyn Fn() -> BTreeMap<String, (f64, f64)> + Send + Sync>,
    /// `{Claude session id: tmux session name}`.
    pub names: Box<dyn Fn() -> BTreeMap<String, String> + Send + Sync>,
    /// Receives each new checkpoint adjustment once.
    pub on_adjust: Option<OnAdjust>,
}

impl Movement {
    /// `Movement(inbox, ledgers, clock, tokens, shares, on_adjust, events_db, names)`;
    /// the token ledger is passed to each [`Movement::annotate`] call.
    pub fn new(
        events: EventStore,
        inputs: MovementInputs,
        clock: Box<dyn Fn() -> f64 + Send + Sync>,
    ) -> Self {
        Self {
            clock,
            events,
            events_db: inputs.events_db,
            shares: inputs.shares,
            names: inputs.names,
            on_adjust: inputs.on_adjust,
            logged: BTreeSet::new(),
            key: None,
            cache: BTreeMap::new(),
        }
    }

    /// `annotate(docs, steps, now)`: copies of `docs` where each open task
    /// carries `data.movement`; `steps` is `{item id: step_progress data}`.
    ///
    /// # Errors
    /// `on_adjust` failed; its rows stay unlogged and the next call
    /// recomputes and offers them again (the script lets the exception
    /// escape before `_logged.update`).
    pub fn annotate(
        &mut self,
        docs: &[Value],
        steps: &BTreeMap<String, Value>,
        now: Option<f64>,
        tokens: Option<&TokenLedger>,
    ) -> std::io::Result<Vec<Value>> {
        let now = now.unwrap_or_else(|| (self.clock)()) as i64;
        let generation = self.events.refresh();
        let is_task = |d: &&Value| {
            d.get("data")
                .and_then(|x| x.get("kind"))
                .and_then(Value::as_str)
                == Some("task")
        };
        let status = |d: &Value| {
            d.get("data")
                .and_then(|x| x.get("status"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let id_of = |d: &Value| {
            d.get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let alltasks: Vec<&Value> = docs.iter().filter(is_task).collect();
        let tasks: Vec<&Value> = alltasks
            .iter()
            .copied()
            .filter(|d| !status(d).is_some_and(|s| CLOSED_STATUSES.contains(&s.as_str())))
            .collect();
        let ids: BTreeSet<String> = tasks.iter().map(|d| id_of(d)).collect();
        let versions = alltasks
            .iter()
            .map(|d| {
                (
                    id_of(d),
                    d.get("version").map(Value::to_string).unwrap_or_default(),
                )
            })
            .collect();
        let step_sig = steps
            .iter()
            .filter(|(i, _)| ids.contains(*i))
            .map(|(i, s)| {
                (
                    i.clone(),
                    s.get("updated").map(Value::to_string).unwrap_or_default(),
                )
            })
            .collect();
        let wal = PathBuf::from(format!("{}-wal", self.events_db.display()));
        let key: Key = (
            generation,
            tokens.map(|t| t.generation),
            now.div_euclid(BUCKET_S),
            [sig(&self.events_db), sig(&wal)],
            versions,
            step_sig,
        );
        if self.key.as_ref() != Some(&key) {
            let tctx = tokens.map(|t| TokenContext {
                ledger: t,
                history: closed_history(docs, t),
                shares: (self.shares)(),
                names: (self.names)(),
            });
            let mut sink = Vec::new();
            let stamps = last_real_stamps(&self.events_db);
            self.cache = tasks
                .iter()
                .map(|d| {
                    let id = id_of(d);
                    let item = ItemRef {
                        id: &id,
                        data: d.get("data").unwrap_or(&Value::Null),
                        steps: steps.get(&id),
                    };
                    let m =
                        movement_for(item, &self.events, now, tctx.as_ref(), &mut sink, &stamps);
                    (id, m)
                })
                .collect();
            self.key = Some(key);
            let fresh: Vec<Adjustment> = sink
                .into_iter()
                .filter(|r| !self.logged.contains(&(r.task.clone(), r.at, r.checkpoint)))
                .collect();
            if !fresh.is_empty()
                && let Some(f) = self.on_adjust.as_mut()
                && let Err(e) = f(&fresh)
            {
                // #12292: nothing marked logged; drop the key so the next
                // call recomputes and retries the append.
                self.key = None;
                return Err(e);
            }
            self.logged
                .extend(fresh.iter().map(|r| (r.task.clone(), r.at, r.checkpoint)));
        }
        Ok(docs
            .iter()
            .map(|d| match self.cache.get(&id_of(d)) {
                Some(m) => {
                    let mut d2 = d.clone();
                    let mut data: Map<String, Value> = d
                        .get("data")
                        .and_then(Value::as_object)
                        .cloned()
                        .unwrap_or_default();
                    data.insert("movement".to_owned(), m.clone());
                    if let Some(o) = d2.as_object_mut() {
                        o.insert("data".to_owned(), Value::Object(data));
                    }
                    d2
                }
                None => d.clone(),
            })
            .collect())
    }
}
