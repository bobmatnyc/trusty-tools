//! `task_events.EventStore`: tracked task-id events from the Architect's
//! message logs and the Intent Ledger logs, read incrementally.
//!
//! Why: the dashboard shows movement from task-id tracking without
//! re-reading multi-megabyte logs on every request; each file is read once,
//! then only its new bytes.
//! What: [`parse_message`] (a `Task:` message line: a strict hand-back
//! pulse becomes a `handback` event with its pct, every other loose id one
//! `relay`/`report` event), [`EventStore`] (`refresh` re-stats at most every
//! [`CHECK_S`], lists ledger directories every [`LISTDIR_S`]; a shrink or a
//! new inode resets a file; a file over [`MAX_INITIAL_BYTES`] is first read
//! from its tail; `events_for` de-duplicates across the two MCP files).
//! Reads only. The ledger directories are an injected callable.
//! Test: `parse_message_matches_python`, `event_store_matches_python`.
// #12292: W3d1 part 2.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use chrono::DateTime;
use serde_json::Value;

use super::events::{Event, TEXT_KEEP, keep, parse_ledger};
use super::iso::epoch;
use super::tag::find_tasks;
use crate::il_agent::pulse::parse_pulse;

/// Events older than this are not kept.
pub const HORIZON_S: i64 = 14 * 86400;
/// A first read of a larger file starts this far from its end.
pub const MAX_INITIAL_BYTES: u64 = 16 << 20;
/// One refresh reads at most this much of a file.
pub const MAX_READ_BYTES: u64 = 64 << 20;
/// Files are re-stated at most this often.
pub const CHECK_S: f64 = 5.0;
/// Ledger directories are listed at most this often.
pub const LISTDIR_S: f64 = 60.0;
/// The message logs and the event kind each yields.
pub const MESSAGE_FILES: [(&str, &str); 4] = [
    ("relays.jsonl", "relay"),
    ("mcp-replies.jsonl", "relay"),
    ("pm-messages.jsonl", "report"),
    ("mcp-messages.jsonl", "report"),
];

/// `parse_message(line, kind)`: `[(task id, Event)]` for one message line.
pub fn parse_message(line: &[u8], kind: &str) -> Vec<(String, Event)> {
    if !line.windows(5).any(|w| w == b"Task:") {
        return Vec::new();
    }
    let Ok(Value::Object(r)) = serde_json::from_slice::<Value>(line) else {
        return Vec::new();
    };
    let at = r.get("ts").and_then(Value::as_str).and_then(epoch);
    let (Some(Value::String(text)), Some(at)) = (r.get("text"), at) else {
        return Vec::new();
    };
    let src = if kind == "report" { "pm" } else { "relay" };
    let (mut out, mut strict): (Vec<(String, Event)>, BTreeSet<String>) =
        (Vec::new(), BTreeSet::new());
    if kind == "report"
        && let Some(p) = parse_pulse(text)
    {
        strict.insert(p.id.clone());
        let done = p.groups.fields[0].as_deref().unwrap_or(text);
        let mut ev = Event::new(at, "handback", src, &keep(done, TEXT_KEEP));
        ev.pct = p.groups.pct;
        out.push((p.id, ev));
    }
    for id in find_tasks(text) {
        if strict.insert(id.clone()) {
            out.push((id, Event::new(at, kind, src, &keep(text, TEXT_KEEP))));
        }
    }
    out
}

/// How a tailed file's lines become events.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Parse {
    /// A message log of this event kind.
    Message(&'static str),
    /// A datg ledger log of this session.
    Ledger(String),
}

/// `_Tail`: one append-only file, its events by task id.
#[derive(Debug, Clone)]
struct Tail {
    path: PathBuf,
    parse: Parse,
    ino: Option<u64>,
    off: u64,
    loaded: bool,
    by_id: BTreeMap<String, Vec<Event>>,
}

impl Tail {
    fn new(path: PathBuf, parse: Parse) -> Self {
        Self {
            path,
            parse,
            ino: None,
            off: 0,
            loaded: false,
            by_id: BTreeMap::new(),
        }
    }

    fn reset(&mut self) {
        (self.ino, self.off, self.loaded) = (None, 0, false);
        self.by_id.clear();
    }

    /// Bytes `[start, start + n)` of the file.
    fn read_at(&self, start: u64, n: u64) -> std::io::Result<Vec<u8>> {
        let mut f = std::fs::File::open(&self.path)?;
        f.seek(SeekFrom::Start(start))?;
        let mut data = Vec::new();
        f.take(n).read_to_end(&mut data)?;
        Ok(data)
    }

    /// `refresh(now)`: true when the set of events changed.
    fn refresh(&mut self, now: f64) -> bool {
        let Ok(st) = std::fs::metadata(&self.path) else {
            let changed = !self.by_id.is_empty();
            self.reset();
            return changed;
        };
        let mut changed = false;
        if Some(st.ino()) != self.ino || st.len() < self.off {
            changed = !self.by_id.is_empty();
            self.reset();
            self.ino = Some(st.ino());
        }
        if st.len() == self.off && self.loaded {
            return changed;
        }
        let mut start = self.off;
        if !self.loaded && st.len() > MAX_INITIAL_BYTES {
            start = st.len() - MAX_INITIAL_BYTES;
        }
        let Ok(mut data) = self.read_at(start, (st.len() - start).min(MAX_READ_BYTES)) else {
            return changed;
        };
        if !self.loaded && start > 0 {
            // A tail read: drop the partial first line.
            match data.iter().position(|b| *b == b'\n') {
                Some(cut) => {
                    data.drain(..=cut);
                    start += cut as u64 + 1;
                }
                None => {
                    start += data.len() as u64;
                    data.clear();
                }
            }
        }
        let end = data.iter().rposition(|b| *b == b'\n').map_or(0, |e| e + 1);
        self.off = start + end as u64;
        self.loaded = true;
        let floor = now - HORIZON_S as f64;
        for ln in super::ledger_files::split_lines(&data[..end]) {
            let evs = match &self.parse {
                Parse::Message(kind) => parse_message(ln, kind),
                Parse::Ledger(session) => parse_ledger(ln, session),
            };
            for (tid, ev) in evs {
                if ev.at as f64 >= floor {
                    self.by_id.entry(tid).or_default().push(ev);
                    changed = true;
                }
            }
        }
        changed
    }
}

/// `LOG_NAME_RE` (`^log(?:-(\d{8}))?\.jsonl$`): `Some(date)` on a match.
fn log_name(n: &str) -> Option<Option<&str>> {
    let mid = n.strip_prefix("log")?.strip_suffix(".jsonl")?;
    if mid.is_empty() {
        return Some(None);
    }
    let d = mid.strip_prefix('-')?;
    (d.len() == 8 && d.bytes().all(|b| b.is_ascii_digit())).then_some(Some(d))
}

/// The injected list of `(session, datg directory)`.
pub type Ledgers = Box<dyn Fn() -> Vec<(String, PathBuf)> + Send + Sync>;

/// All tracked events by exact task id.
pub struct EventStore {
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    ledgers: Ledgers,
    /// Bumps whenever any file's events change.
    pub generation: u64,
    tails: Vec<Tail>,
    checked: f64,
    listed: f64,
}

impl std::fmt::Debug for EventStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventStore")
            .field("generation", &self.generation)
            .field("tails", &self.tails.len())
            .finish_non_exhaustive()
    }
}

impl EventStore {
    /// `EventStore(inbox, ledgers, clock)`.
    pub fn new(inbox: &Path, ledgers: Ledgers, clock: Box<dyn Fn() -> f64 + Send + Sync>) -> Self {
        let tails = MESSAGE_FILES
            .iter()
            .map(|(name, kind)| Tail::new(inbox.join(name), Parse::Message(kind)))
            .collect();
        Self {
            clock,
            ledgers,
            generation: 0,
            tails,
            checked: 0.0,
            listed: 0.0,
        }
    }

    /// `_discover_ledger_logs(now)`: names are taken in sorted order.
    fn discover_ledger_logs(&mut self, now: f64) {
        let keep_from = DateTime::from_timestamp((now - (HORIZON_S + 86400) as f64) as i64, 0)
            .map(|d| d.format("%Y%m%d").to_string())
            .unwrap_or_default();
        let mut want: BTreeSet<PathBuf> = BTreeSet::new();
        for (session, dir) in (self.ledgers)() {
            let Ok(rd) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut names: Vec<String> = rd
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for n in names {
                let Some(date) = log_name(&n) else { continue };
                if date.is_some_and(|d| d < keep_from.as_str()) {
                    continue;
                }
                let p = dir.join(&n);
                if !self.tails.iter().any(|t| t.path == p) {
                    self.tails
                        .push(Tail::new(p.clone(), Parse::Ledger(session.clone())));
                }
                want.insert(p);
            }
        }
        self.tails.retain(|t| {
            let base = t.path.file_name().map(|n| n.to_string_lossy().into_owned());
            !base.is_some_and(|b| log_name(&b).is_some()) || want.contains(&t.path)
        });
    }

    /// `refresh()`: the generation number after reading new bytes.
    pub fn refresh(&mut self) -> u64 {
        let now = (self.clock)();
        if now - self.checked < CHECK_S && self.checked != 0.0 {
            return self.generation;
        }
        self.checked = now;
        if now - self.listed >= LISTDIR_S {
            self.listed = now;
            self.discover_ledger_logs(now);
        }
        let mut any = false;
        for t in &mut self.tails {
            any |= t.refresh(now);
        }
        if any {
            self.generation += 1;
        }
        self.generation
    }

    /// `events_for(task_id)`: oldest first, de-duplicated on
    /// `(at, kind, text[:160])` (the first file in read order wins).
    pub fn events_for(&self, task_id: &str) -> Vec<Event> {
        let floor = (self.clock)() - HORIZON_S as f64;
        let mut seen: BTreeSet<(i64, String, String)> = BTreeSet::new();
        let mut out: Vec<Event> = Vec::new();
        for t in &self.tails {
            for ev in t.by_id.get(task_id).map_or(&[][..], Vec::as_slice) {
                let k = (ev.at, ev.kind.clone(), keep(&ev.text, 160));
                if ev.at as f64 >= floor && seen.insert(k) {
                    out.push(ev.clone());
                }
            }
        }
        out.sort_by(|a, b| (a.at, &a.kind).cmp(&(b.at, &b.kind)));
        out
    }
}
