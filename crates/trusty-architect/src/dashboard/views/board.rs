//! `board_feed.py`: GitHub Project board counts and recent moves on the
//! dashboard session rows.
//!
//! Why: a factory session's dashboard row shows where its board stands and
//! what moved. The poller runs the script every cycle; its own cadence gate
//! decides whether a board is due. This is its port (#12299 W4b slice 5).
//! What: [`run`] reads the snapshot state file and the owner's presence
//! state, picks the due boards (active 15 min, remote, mobile and away
//! 60 min, sleeping never; a board's `min_interval_s` raises the floor),
//! reads each gh account's GraphQL budget once and skips a board under
//! `floor`, pages the board ([`fetch_items`]), counts items by Status, diffs
//! the item-to-status map against the stored snapshot (the first sight of a
//! board records no changes; an old snapshot without `v` diffs moves only),
//! keeps the last [`KEEP`] changes and writes a `board` field on each mapped
//! `sessions/<S>` document, pinned with `if_version`. A gh failure logs one
//! line and keeps the board's old data. Lines the script prints go to `log`.
//! Test: `board_matches_python_goldens` (tests/views_parity.rs) and the
//! `board_feed` replay recordings (tests/replay_feeds.rs).
// #12299: W4b slice 5, board_feed.py.

use super::board_gh::{Fail, GhRunner, fetch_items, graphql_remaining};
use super::feed::item;
use super::feed_store::{FeedStore, write_feed};
use super::{ViewsError, dict, text};
use crate::architect_config::RigBoard;
use crate::dashboard::store::py::PyStoreError;
use crate::hooks::py::eq as py_eq;
use crate::pyjson_load::PyValue;
use crate::pyval::{get, py_str, repr, truthy, type_name};

/// `KEEP`: changes kept per board.
pub const KEEP: usize = 10;
/// `BUDGET_FLOOR`: skip a board when its account has fewer GraphQL points.
pub const BUDGET_FLOOR: i64 = 1000;
/// `SNAP_V`: the snapshot format written by the paged query.
const SNAP_V: i64 = 2;
/// `NO_STATUS`.
const NO_STATUS: &str = "No Status";
/// `user_state.STATES`.
const STATES: [&str; 5] = ["active", "remote", "mobile", "away", "sleeping"];

/// `INTERVAL_S`: the polling interval per presence state; sleeping: none.
fn interval_s(state: &str) -> Option<i64> {
    match state {
        "active" => Some(15 * 60),
        "remote" | "mobile" | "away" => Some(60 * 60),
        _ => None,
    }
}

/// Opens the dashboard store with an actor (`None`: the store's default).
pub type OpenStore<'a> = &'a dyn Fn(Option<&str>) -> Result<FeedStore, ViewsError>;

/// One run's inputs (`run(now, state_path, store_root, boards, ...)`).
pub struct BoardRun<'a> {
    /// `now` (Unix seconds).
    pub now: f64,
    /// The snapshot state file.
    pub state_path: &'a str,
    /// The boards, in order.
    pub boards: &'a [RigBoard],
    /// `--force`: ignore the cadence gate.
    pub force: bool,
    /// `--dry-run`: compute the counts, write nothing.
    pub dry_run: bool,
    /// The presence state; `None` reads `meta/settings`.
    pub user_state: Option<String>,
    /// The GraphQL budget floor.
    pub floor: i64,
    /// The `gh` runner.
    pub gh: &'a dyn GhRunner,
    /// The store opener (`Store(store_root, actor=...)`).
    pub open: OpenStore<'a>,
    /// `fetch_items.last_cost`: set by every board read, kept on an error.
    pub last_cost: std::cell::Cell<i64>,
}

/// `run`'s answer: `{ran, wrote, conflicts, errors, boards, skipped}`.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct BoardOut {
    /// A board was due.
    pub ran: bool,
    /// Session documents written.
    pub wrote: Vec<String>,
    /// Session documents skipped on a conflict.
    pub conflicts: Vec<String>,
    /// Store and state errors.
    pub errors: Vec<String>,
    /// The counts per board read.
    pub(crate) boards: Vec<(String, PyValue)>,
    /// Boards skipped for budget.
    pub skipped: Vec<String>,
    /// What the store wrote to stderr.
    pub stderr: String,
}

impl BoardOut {
    /// The answer as the script's `json.dumps` text.
    pub fn to_json(&self) -> String {
        super::dumps(&self.to_value())
    }

    /// The board keys and `json.dumps` of their counts, in order.
    pub fn counts(&self) -> Vec<(String, String)> {
        self.boards
            .iter()
            .map(|(k, c)| (k.clone(), super::dumps(c)))
            .collect()
    }

    /// The answer as the script's dict.
    pub(crate) fn to_value(&self) -> PyValue {
        let list = |v: &[String]| PyValue::List(v.iter().map(|s| text(s.as_str())).collect());
        dict(vec![
            ("ran", PyValue::Bool(self.ran)),
            ("wrote", list(&self.wrote)),
            ("conflicts", list(&self.conflicts)),
            ("errors", list(&self.errors)),
            ("boards", PyValue::Dict(self.boards.clone())),
            ("skipped", list(&self.skipped)),
        ])
    }

    /// `str(list)` of one of the lists, as the summary line prints it.
    pub fn repr_list(v: &[String]) -> String {
        repr(&PyValue::List(v.iter().map(|s| text(s.as_str())).collect()))
    }
}

/// `load_state(path)`: the state dict; anything unreadable is `{}`.
fn load_state(path: &str) -> Vec<(String, PyValue)> {
    match super::load_json(path) {
        Ok(PyValue::Dict(p)) => p,
        _ => Vec::new(),
    }
}

/// `user_state.read(root)["state"]`.
fn read_user_state(open: OpenStore<'_>) -> Result<String, ViewsError> {
    let mut st = open(None)?;
    let data = match st.get("meta", "settings") {
        Ok(d) => d.data,
        Err(PyStoreError::NotFound(_)) => return Ok("active".into()),
        Err(e) => return Err(super::feed_store::store_err(&e)),
    };
    Ok(match get(&data, "user_state") {
        Some(PyValue::Str(s)) if STATES.contains(&s.as_str()) => s.clone(),
        _ => "active".into(),
    })
}

/// `"last_run" in v`.
fn has_last_run(v: &PyValue) -> Result<bool, ViewsError> {
    match v {
        PyValue::Dict(p) => Ok(p.iter().any(|(k, _)| k == "last_run")),
        PyValue::List(l) => Ok(l.iter().any(|x| py_eq(x, &text("last_run")))),
        PyValue::Str(s) => Ok(s.contains("last_run")),
        other => Err(ViewsError::new(
            "TypeError",
            format!(
                "argument of type '{}' is not a container or iterable",
                type_name(other)
            ),
        )),
    }
}

/// `due(state, user_state, now, board)`: the cadence gate allows a poll.
fn due(state: &PyValue, us: &str, now: f64, board: &RigBoard) -> Result<bool, ViewsError> {
    let Some(iv) = interval_s(us).map(|iv| iv.max(board.min_interval_s)) else {
        return Ok(false);
    };
    let last = super::get_attr(state, "last_run")?
        .filter(|v| truthy(v))
        .cloned()
        .unwrap_or(super::int(0));
    let last = crate::hooks::py::py_float(&last).map_err(|e| ViewsError::new(&e.kind, e.msg))?;
    Ok(now - last >= iv as f64)
}

/// `snapshot_of(items)`: `{item id: {"s": status, "n": label}}`; the label
/// is `#<number>`, else the title cut to 40 characters.
fn snapshot_of(items: &[PyValue]) -> Vec<(String, PyValue)> {
    let mut snap: Vec<(String, PyValue)> = Vec::new();
    let empty = PyValue::Dict(Vec::new());
    for it in items {
        let Some(id) = get(it, "id").filter(|v| truthy(v)) else {
            continue;
        };
        let c = get(it, "content")
            .filter(|c| matches!(c, PyValue::Dict(_)))
            .unwrap_or(&empty);
        let label = match get(c, "number").filter(|n| truthy(n)) {
            Some(n) => format!("#{}", py_str(n)),
            None => {
                let pick = [get(c, "title"), get(it, "title")]
                    .into_iter()
                    .flatten()
                    .find(|v| truthy(v));
                py_str(pick.unwrap_or(id)).chars().take(40).collect()
            }
        };
        let status = get(it, "status")
            .filter(|s| truthy(s))
            .map_or_else(|| NO_STATUS.to_owned(), py_str);
        let entry = dict(vec![("s", text(status)), ("n", text(label))]);
        let key = py_str(id);
        match snap.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = entry,
            None => snap.push((key, entry)),
        }
    }
    snap
}

/// `count_by_status(snap)`: items per status, most first, then by name.
fn count_by_status(snap: &[(String, PyValue)]) -> PyValue {
    let mut counts: Vec<(String, i64)> = Vec::new();
    for (_, v) in snap {
        let s = get(v, "s").map(py_str).unwrap_or_default();
        match counts.iter_mut().find(|(k, _)| *k == s) {
            Some(c) => c.1 += 1,
            None => counts.push((s, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    PyValue::Dict(
        counts
            .into_iter()
            .map(|(k, n)| (k, super::int(n)))
            .collect(),
    )
}

fn change(ts: &str, item_label: PyValue, from: PyValue, to: PyValue) -> PyValue {
    dict(vec![
        ("ts", text(ts)),
        ("item", item_label),
        ("from", from),
        ("to", to),
    ])
}

/// `diff(old, new, ts)`: added (`from` `(none)`), moved, then removed (`to`
/// `(removed)`).
fn diff(
    old: &[(String, PyValue)],
    new: &[(String, PyValue)],
    ts: &str,
) -> Result<Vec<PyValue>, ViewsError> {
    let mut out = Vec::new();
    for (k, v) in new {
        match old.iter().find(|(o, _)| o == k) {
            None => out.push(change(
                ts,
                item(v, "n")?.clone(),
                text("(none)"),
                item(v, "s")?.clone(),
            )),
            Some((_, o)) => {
                let was = item(o, "s")?;
                if !py_eq(was, item(v, "s")?) {
                    out.push(change(
                        ts,
                        item(v, "n")?.clone(),
                        was.clone(),
                        item(v, "s")?.clone(),
                    ));
                }
            }
        }
    }
    for (k, v) in old {
        if !new.iter().any(|(n, _)| n == k) {
            out.push(change(
                ts,
                item(v, "n")?.clone(),
                item(v, "s")?.clone(),
                text("(removed)"),
            ));
        }
    }
    Ok(out)
}

/// `list(v)` for the stored `recent` changes.
fn as_list(v: &PyValue) -> Result<Vec<PyValue>, ViewsError> {
    match v {
        PyValue::List(l) => Ok(l.clone()),
        PyValue::Dict(p) => Ok(p.iter().map(|(k, _)| text(k.as_str())).collect()),
        PyValue::Str(s) => Ok(s.chars().map(|c| text(c.to_string())).collect()),
        other => Err(ViewsError::new(
            "TypeError",
            format!("'{}' object is not iterable", type_name(other)),
        )),
    }
}

/// `poll_board(board, prev, now, fetch)`: the new per-board state and the
/// `board` field, or `None` after a logged read failure.
fn poll_board(
    r: &BoardRun<'_>,
    board: &RigBoard,
    prev: &PyValue,
    log: &mut String,
) -> Result<Option<(PyValue, PyValue)>, ViewsError> {
    let mut cost = r.last_cost.get();
    let got = fetch_items(board, r.gh, r.floor, &mut cost);
    r.last_cost.set(cost);
    let items = match got {
        Ok(i) => i,
        Err(Fail::Runtime(e)) => {
            log.push_str(&format!(
                "board_feed: {} not read ({e}); keeping old data\n",
                board.key
            ));
            return Ok(None);
        }
        Err(Fail::Raise(e)) => return Err(e),
    };
    let snap = snapshot_of(&items);
    let ts = crate::classify::alerts::iso(r.now.floor());
    let old = super::get_attr(prev, "snapshot")?;
    let mut changes = match old {
        Some(PyValue::Dict(o)) => diff(o, &snap, &ts)?,
        _ => Vec::new(),
    };
    let v = super::get_attr(prev, "v")?
        .cloned()
        .unwrap_or(PyValue::Null);
    if matches!(old, Some(PyValue::Dict(_))) && !py_eq(&v, &super::int(SNAP_V)) {
        changes.retain(|c| {
            !crate::pyval::is_str(get(c, "from"), "(none)")
                && !crate::pyval::is_str(get(c, "to"), "(removed)")
        });
    }
    let stored = super::get_attr(prev, "recent")?
        .cloned()
        .unwrap_or(PyValue::List(Vec::new()));
    changes.extend(as_list(&stored)?);
    changes.truncate(KEEP);
    let recent = PyValue::List(changes);
    let field = dict(vec![
        ("project", text(board.key.as_str())),
        ("url", text(board.url.as_str())),
        ("counts", count_by_status(&snap)),
        ("recent", recent.clone()),
        ("polled_at", text(ts)),
    ]);
    let new = dict(vec![
        ("v", super::int(SNAP_V)),
        ("snapshot", PyValue::Dict(snap)),
        ("recent", recent),
        ("last_run", PyValue::Float(r.now)),
    ]);
    Ok(Some((new, field)))
}

/// `apply_board(store, board, field, summary)`.
fn apply_board(
    st: &mut FeedStore,
    board: &RigBoard,
    field: &PyValue,
    out: &mut BoardOut,
) -> Result<(), ViewsError> {
    let docs = match st.list("sessions") {
        Ok(d) => d,
        Err(e @ PyStoreError::Os { .. }) => return Err(super::feed_store::store_err(&e)),
        Err(e) => {
            out.errors.push(e.to_string());
            return Ok(());
        }
    };
    for d in docs {
        let mapped = match get(&d.data, "name") {
            Some(PyValue::Str(n)) => board.sessions.contains(n),
            _ => false,
        };
        if !mapped {
            continue;
        }
        let body = dict(vec![("board", field.clone())]);
        match st.write("update", "sessions", &d.id, Some(&body), Some(&d.version)) {
            Ok(()) => out.wrote.push(d.id.clone()),
            Err(PyStoreError::Conflict(_) | PyStoreError::NotFound(_)) => {
                out.conflicts.push(d.id.clone())
            }
            Err(e) => out.errors.push(format!("sessions/{}: {e}", d.id)),
        }
    }
    Ok(())
}

/// `run(...)`: poll each due board once; see the module doc.
///
/// Why: the poller's board step, which must never crash the cycle.
/// What: the script's `run`; the lines it prints are appended to `log`.
/// Test: `board_matches_python_goldens`.
///
/// # Errors
/// An exception the script lets escape (its `main` prints it as
/// `board_feed: ERROR <Class>: <message>`).
pub fn run(r: &BoardRun<'_>, log: &mut String) -> Result<BoardOut, ViewsError> {
    let mut out = BoardOut::default();
    let mut state = PyValue::Dict(load_state(r.state_path));
    let us = match r.user_state.as_deref().filter(|s| !s.is_empty()) {
        Some(s) => s.to_owned(),
        None => read_user_state(r.open)?,
    };
    let PyValue::Dict(pairs) = &mut state else {
        return Ok(out);
    };
    if !pairs.iter().any(|(k, _)| k == "boards") {
        pairs.push(("boards".into(), PyValue::Dict(Vec::new())));
    }
    let legacy = dict(vec![(
        "last_run",
        get(&state, "last_run").cloned().unwrap_or(super::int(0)),
    )]);
    let bget = |state: &PyValue, key: &str| -> Result<PyValue, ViewsError> {
        let bstate = get(state, "boards").cloned().unwrap_or(PyValue::Null);
        Ok(super::get_attr(&bstate, key)?
            .cloned()
            .unwrap_or(PyValue::Dict(Vec::new())))
    };
    let mut todo = Vec::new();
    for b in r.boards {
        let pick = if r.force || r.dry_run {
            true
        } else {
            let own = bget(&state, &b.key)?;
            due(
                if has_last_run(&own)? { &own } else { &legacy },
                &us,
                r.now,
                b,
            )?
        };
        if pick {
            todo.push(b);
        }
    }
    if todo.is_empty() {
        return Ok(out);
    }
    out.ran = true;
    let mut store = if r.dry_run {
        None
    } else {
        Some((r.open)(Some("poller"))?)
    };
    let mut left: Vec<(String, Option<i64>)> = Vec::new();
    for b in todo {
        if !left.iter().any(|(c, _)| *c == b.gh_config) {
            let got = match graphql_remaining(b, r.gh) {
                Ok(n) => Some(n),
                Err(Fail::Runtime(e)) => {
                    log.push_str(&format!(
                        "board_feed: {} budget not read ({e})\n",
                        b.gh_config
                    ));
                    None
                }
                Err(Fail::Raise(e)) => return Err(e),
            };
            left.push((b.gh_config.clone(), got));
        }
        let have = left
            .iter()
            .find(|(c, _)| *c == b.gh_config)
            .and_then(|(_, n)| *n);
        if have.is_none_or(|n| n < r.floor) {
            let shown = have.map_or_else(|| "None".to_owned(), |n| n.to_string());
            log.push_str(&format!(
                "board_feed: {} skipped: GraphQL remaining {shown} < {}; keeping old data\n",
                b.key, r.floor
            ));
            out.skipped.push(b.key.clone());
            continue;
        }
        let prev = bget(&state, &b.key)?;
        let Some((new, field)) = poll_board(r, b, &prev, log)? else {
            continue;
        };
        let counts = get(&field, "counts").cloned().unwrap_or(PyValue::Null);
        match out.boards.iter_mut().find(|(k, _)| *k == b.key) {
            Some(slot) => slot.1 = counts,
            None => out.boards.push((b.key.clone(), counts)),
        }
        let Some(st) = store.as_mut() else {
            continue;
        };
        set_board_state(&mut state, &b.key, new)?;
        apply_board(st, b, &field, &mut out)?;
    }
    if let Some(st) = store.as_mut() {
        out.stderr = st.take_stderr();
    }
    if !r.dry_run {
        if let PyValue::Dict(p) = &mut state {
            set_key(p, "last_run", PyValue::Float(r.now));
        }
        if let Err(e) = write_feed(&state, r.state_path) {
            out.errors.push(format!("state not saved: {}", e.message));
        }
    }
    Ok(out)
}

/// `dict[key] = v`, keeping the key's place.
fn set_key(p: &mut Vec<(String, PyValue)>, key: &str, v: PyValue) {
    match p.iter_mut().find(|(k, _)| k == key) {
        Some(slot) => slot.1 = v,
        None => p.push((key.to_owned(), v)),
    }
}

/// `bstate[key] = new` on the state's `boards` dict.
fn set_board_state(state: &mut PyValue, key: &str, new: PyValue) -> Result<(), ViewsError> {
    let PyValue::Dict(p) = state else {
        return Ok(());
    };
    match p.iter_mut().find(|(k, _)| k == "boards") {
        Some((_, PyValue::Dict(b))) => {
            set_key(b, key, new);
            Ok(())
        }
        Some((_, other)) => Err(ViewsError::new(
            "TypeError",
            format!(
                "'{}' object does not support item assignment",
                type_name(other)
            ),
        )),
        None => Ok(()),
    }
}
