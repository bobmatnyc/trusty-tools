//! `task_tokens.TokenLedger`: the per-task token ledger, read incrementally
//! from the Claude transcripts.
//!
//! Why: every token spent must land on one task id or on its session's
//! `unattributed` bucket, and a refresh must cost only the new bytes of each
//! transcript (a first scan reads gigabytes).
//! What: [`discover`] (mains, then `<session>/subagents/agent-*.jsonl`,
//! modified inside the horizon), [`TokenLedger`] (`refresh` reads each file
//! from its stored offset, complete lines only; `task_rows`,
//! `session_share`, `snapshot`). Attribution is the script's: a main turn
//! takes the last `Task:` prompt of its session within 12 h; a subagent turn
//! takes its dispatch prompt's id, else its parent's task at its first line.
//! The state file is a writer: it loads from and saves to a
//! [`ShadowRoot`] only (#12292 item 3). A replaced, cut or returned
//! transcript is reread whole and its counted turns (up to `hi`) skipped;
//! each discovery prunes the file state (`token_prune`). See
//! Architect df1e618b8c, 9222f6e13b.
//! Test: `token_ledger_matches_python`, `token_reread_matches_python`,
//! `token_prune_matches_python` (tests/tasks_track_part2.rs).
// #12292: W3d1 part 2.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use super::events::is_truthy;
use super::iso::{epoch, hour_epoch, hour_key};
use super::shadow::ShadowRoot;
use super::token_prune::prune_files;
use super::tokens::{
    UNATTRIBUTED, effort_of, prompt_task, split_key, thinking_tokens, unit, usage_counts,
};

/// Rows and files older than this are dropped.
pub const HORIZON_S: i64 = 14 * 86400;
/// A main turn keeps its last `Task:` prompt this long.
pub const STICKY_MAX_S: i64 = 12 * 3600;
/// Directory discovery runs at most this often.
pub const DISCOVER_S: f64 = 120.0;
/// The state file is saved at most this often.
pub const SAVE_S: f64 = 30.0;
/// The per-main timeline of tagged prompts keeps this many entries.
pub const MAX_TIMELINE: usize = 400;

pub use super::ledger_files::{Counts, FileState, Found, discover, raw_total};
use super::ledger_files::{
    ascii, has, num, py_max, py_mtime, reread_skip, split_lines, stamp, zero,
};

/// The incremental ledger. `rows` is `{"hour|session|task|effort": counts}`.
pub struct TokenLedger {
    base: PathBuf,
    shadow: Option<ShadowRoot>,
    clock: Box<dyn Fn() -> f64 + Send + Sync>,
    /// Per-file state, by path.
    pub files: BTreeMap<String, FileState>,
    /// The rows.
    rows: BTreeMap<String, Counts>,
    /// Row keys in the script's dict order: loaded keys sorted, new keys
    /// appended (task_rows ties and float sums follow it).
    order: Vec<String>,
    /// Bumps on every refresh that changed a row.
    pub generation: u64,
    discovered: f64,
    saved: f64,
    list: Vec<Found>,
}

impl std::fmt::Debug for TokenLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenLedger")
            .field("base", &self.base)
            .field("files", &self.files.len())
            .field("rows", &self.rows.len())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl TokenLedger {
    /// `TokenLedger(base, state_path, clock)`; the state, when kept, is the
    /// trial store's `task-tokens-state.json`.
    pub fn new(
        base: &Path,
        shadow: Option<ShadowRoot>,
        clock: Box<dyn Fn() -> f64 + Send + Sync>,
    ) -> Self {
        let mut led = Self {
            base: base.to_path_buf(),
            shadow,
            clock,
            files: BTreeMap::new(),
            rows: BTreeMap::new(),
            order: Vec::new(),
            generation: 0,
            discovered: 0.0,
            saved: 0.0,
            list: Vec::new(),
        };
        led.load();
        led
    }

    fn load(&mut self) {
        let Some(path) = self.shadow.as_ref().map(ShadowRoot::token_state) else {
            return;
        };
        let Ok(text) = std::fs::read(&path) else {
            return;
        };
        let Ok(st) = serde_json::from_slice::<Value>(&text) else {
            return;
        };
        if let (Some(1), Some(files), Some(rows)) = (
            st.get("v").and_then(Value::as_i64),
            st.get("files").and_then(Value::as_object),
            st.get("rows").and_then(Value::as_object),
        ) {
            // An entry that is not an object with a string `kind` is skipped.
            self.files = files
                .iter()
                .filter(|(_, v)| v.get("kind").is_some_and(Value::is_string))
                .map(|(k, v)| (k.clone(), FileState::from_json(v)))
                .collect();
            self.rows = rows
                .iter()
                .map(|(k, v)| {
                    let r = v.as_array().map_or_else(Vec::new, |a| {
                        a.iter().map(|x| x.as_i64().unwrap_or(0)).collect()
                    });
                    (k.clone(), r)
                })
                .collect();
            self.order = self.rows.keys().cloned().collect();
        }
    }

    /// `snapshot()`: canonical JSON (sorted keys, `(",", ":")`, ASCII).
    pub fn snapshot(&self) -> String {
        #[derive(Serialize)]
        struct Snap<'a> {
            files: &'a BTreeMap<String, FileState>,
            rows: &'a BTreeMap<String, Counts>,
            v: u8,
        }
        let snap = Snap {
            files: &self.files,
            rows: &self.rows,
            v: 1,
        };
        serde_json::to_string(&snap).map_or_else(|_| String::new(), |s| ascii(&s))
    }

    /// `save(force)`: write the snapshot to the trial store (at most every
    /// [`SAVE_S`] unless forced). A failure is logged, as the script does.
    pub fn save_shadow(&mut self, force: bool) {
        if let Err(e) = self.try_save_shadow(force) {
            tracing::warn!("task_tokens: cannot save state: {e}");
        }
    }

    /// [`Self::save_shadow`] answering the failure, for a caller that prints
    /// it (the CLI's `task_tokens: cannot save state: ...` line). A failed
    /// save leaves the stored offsets where they were, so the next run reads
    /// the same bytes again.
    ///
    /// # Errors
    /// The script's `OSError` text for the failed step.
    // #12292: the save failure reaches the caller (the CLI prints it).
    pub fn try_save_shadow(&mut self, force: bool) -> Result<(), String> {
        let Some(shadow) = self.shadow.clone() else {
            return Ok(());
        };
        let now = (self.clock)();
        if !force && now - self.saved < SAVE_S {
            return Ok(());
        }
        self.saved = now;
        let path = shadow.token_state();
        let tmp = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
        let os = |e: &std::io::Error, p: &Path| crate::writers::errno_text(e, &p.to_string_lossy());
        std::fs::create_dir_all(shadow.dir()).map_err(|e| os(&e, shadow.dir()))?;
        std::fs::write(&tmp, self.snapshot()).map_err(|e| os(&e, &tmp))?;
        std::fs::rename(&tmp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            os(&e, &tmp)
        })
    }

    fn add(&mut self, key: String, counts: [i64; 5], thinking: i64) {
        if !self.rows.contains_key(&key) {
            self.order.push(key.clone());
        }
        let r = self.rows.entry(key).or_insert_with(|| vec![0; 7]);
        if r.len() < 7 {
            r.resize(7, 0);
        }
        for (i, c) in counts.iter().enumerate() {
            r[i] += c;
        }
        r[5] += 1;
        r[6] += thinking;
    }

    /// `_bind_sub(st, ts)`: the parent main's task at `ts`.
    fn bind_sub(&self, path: &str, session: &str, ts: i64) -> String {
        let parent = Path::new(path)
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .map(|p| {
                p.join(format!("{session}.jsonl"))
                    .to_string_lossy()
                    .into_owned()
            })
            .and_then(|p| self.files.get(&p));
        let tl = parent.and_then(|p| p.tl.as_deref()).unwrap_or_default();
        tl.iter()
            .rev()
            .find(|(t, _)| *t <= ts)
            .map_or(UNATTRIBUTED.to_owned(), |(t, tid)| {
                if ts - t <= STICKY_MAX_S {
                    tid.clone()
                } else {
                    UNATTRIBUTED.to_owned()
                }
            })
    }

    /// `_turn(st, d, now)`. Every turn line raises `hi`; a turn at or before
    /// `skip` was counted before a reread and adds nothing (Architect
    /// 9222f6e13b).
    fn turn(&mut self, path: &str, d: &Value, now: f64) {
        let msg = d.get("message").filter(|m| is_truthy(m));
        let u = msg.and_then(|m| m.get("usage")).filter(|u| u.is_object());
        let at = d.get("timestamp").and_then(Value::as_str).and_then(stamp);
        let (Some(u), Some(at)) = (u, at) else { return };
        let Some(st) = self.files.get_mut(path) else {
            return;
        };
        st.hi = Some(py_max(st.hi.take().unwrap_or_else(zero), num(at)));
        let ts = at as i64; // `int()` truncates toward zero
        if (ts as f64) < now - HORIZON_S as f64 {
            return;
        }
        let mid = msg
            .and_then(|m| m.get("id"))
            .filter(|v| is_truthy(v))
            .or_else(|| d.get("uuid").filter(|v| is_truthy(v)))
            .cloned();
        if mid.as_ref().is_some_and(|m| st.last.contains(m)) {
            return;
        }
        if let Some(m) = mid {
            st.last = vec![m];
        }
        if at
            <= st
                .skip
                .as_ref()
                .and_then(serde_json::Number::as_f64)
                .unwrap_or(0.0)
        {
            return;
        }
        let (kind, session) = (st.kind.clone(), st.session.clone().unwrap_or_default());
        let task = if kind == "sub" {
            if !self.files.get(path).is_some_and(FileState::bound) {
                let t = self.bind_sub(path, &session, ts);
                if let Some(st) = self.files.get_mut(path) {
                    st.bind = Some(t);
                    st.bound = Some(true);
                }
            }
            self.files
                .get(path)
                .and_then(|s| s.bind.clone())
                .unwrap_or_default()
        } else {
            match self.files.get(path).and_then(|s| s.cur.as_ref()) {
                Some((t, tid)) if (0..=STICKY_MAX_S).contains(&(ts - t)) => tid.clone(),
                _ => UNATTRIBUTED.to_owned(),
            }
        };
        let key = format!("{}|{session}|{task}|{}", hour_key(ts), effort_of(d));
        self.add(key, usage_counts(u), thinking_tokens(u));
    }

    fn user_line(&mut self, path: &str, kind: &str, d: &Value) {
        let (tid, ts) = (
            prompt_task(d),
            d.get("timestamp").and_then(Value::as_str).and_then(epoch),
        );
        let Some(ts) = ts else { return };
        let bound = self.files.get(path).is_some_and(FileState::bound);
        if kind == "main" {
            if let (Some(tid), Some(st)) = (tid, self.files.get_mut(path)) {
                st.cur = Some((ts, tid.clone()));
                let tl = st.tl.get_or_insert_with(Vec::new);
                tl.push((ts, tid));
                let n = tl.len();
                tl.drain(..n.saturating_sub(MAX_TIMELINE));
            }
        } else if kind == "sub" && !bound {
            let task = match tid {
                Some(t) => t,
                None => {
                    let session = self
                        .files
                        .get(path)
                        .and_then(|s| s.session.clone())
                        .unwrap_or_default();
                    self.bind_sub(path, &session, ts)
                }
            };
            if let Some(st) = self.files.get_mut(path) {
                st.bind = Some(task);
                st.bound = Some(true);
            }
        }
    }

    /// `_read(...)`: true when new complete lines were consumed.
    fn read(&mut self, f: &Found, now: f64) -> bool {
        let (path, kind, project, session) = f;
        let st = self
            .files
            .entry(path.clone())
            .or_insert_with(|| FileState::fresh(kind));
        st.session = Some(session.clone());
        st.project.clone_from(project);
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        // Architect df1e618b8c, 9222f6e13b: replaced, cut or returned from
        // missing (no inode): reread it all, skipping the turns counted.
        if st.off > 0 && (meta.len() < st.off || Some(meta.ino()) != st.ino) {
            st.skip = Some(reread_skip(st));
            st.off = 0;
        }
        st.ino = Some(meta.ino());
        st.mtime = Some(num(py_mtime(&meta)));
        if meta.len() == st.off {
            return false;
        }
        let mut data = Vec::new();
        let off = st.off;
        let ok = std::fs::File::open(path).and_then(|mut fh| {
            fh.seek(SeekFrom::Start(off))?;
            fh.take(meta.len().saturating_sub(off))
                .read_to_end(&mut data)
        });
        if ok.is_err() {
            return false;
        }
        let Some(end) = data.iter().rposition(|b| *b == b'\n') else {
            return false;
        };
        st.off += end as u64 + 1;
        let kind = st.kind.clone();
        for ln in split_lines(&data[..=end]) {
            if has(ln, b"\"type\":\"assistant\"") && has(ln, b"\"usage\"") {
                if let Ok(d) = serde_json::from_slice::<Value>(ln) {
                    self.turn(path, &d, now);
                }
            } else if has(ln, b"\"type\":\"user\"")
                && (has(ln, b"Task:")
                    || (kind == "sub" && !self.files.get(path).is_some_and(FileState::bound)))
                && let Ok(d) = serde_json::from_slice::<Value>(ln)
            {
                self.user_line(path, &kind, &d);
            }
        }
        true
    }

    /// `refresh(budget_s)`: read every transcript's new bytes; true when a
    /// row changed. A budget stops early; the next call resumes.
    pub fn refresh(&mut self, budget: Option<Duration>) -> bool {
        let (t0, now) = (Instant::now(), (self.clock)());
        let mut pruned_files = false;
        if now - self.discovered >= DISCOVER_S || self.list.is_empty() {
            self.discovered = now;
            let found = discover(&self.base, now - HORIZON_S as f64);
            // The prune runs first, so a dropped entry is not read this sweep.
            let known: Vec<Found> = {
                let seen: HashSet<&str> = found.iter().map(|f| f.0.as_str()).collect();
                pruned_files = prune_files(&mut self.files, &seen, now - HORIZON_S as f64);
                self.files
                    .iter()
                    .filter(|(p, _)| !seen.contains(p.as_str()))
                    .filter_map(|(p, s)| {
                        let kind = if s.kind == "sub" { "sub" } else { "main" };
                        s.session
                            .clone()
                            .map(|sess| (p.clone(), kind, s.project.clone(), sess))
                    })
                    .collect()
            };
            let mut all = found;
            all.extend(known);
            all.sort_by(|a, b| (a.1 != "main", &a.0).cmp(&(b.1 != "main", &b.0)));
            self.list = all;
        }
        let mut changed = false;
        for f in self.list.clone() {
            if budget.is_some_and(|b| t0.elapsed() > b) {
                break;
            }
            changed |= self.read(&f, now);
        }
        let floor = now - HORIZON_S as f64;
        let before = self.rows.len();
        self.rows.retain(|k, _| {
            let h = k.split('|').next().unwrap_or_default();
            hour_epoch(h).is_none_or(|e| e as f64 >= floor)
        });
        changed |= self.rows.len() != before;
        let rows = &self.rows;
        self.order.retain(|k| rows.contains_key(k));
        if changed {
            self.generation += 1;
        }
        if changed || pruned_files {
            self.save_shadow(false);
        }
        changed
    }

    /// The rows in the script's dict order.
    pub fn rows_ordered(&self) -> impl Iterator<Item = (&String, &Counts)> {
        self.order
            .iter()
            .filter_map(|k| self.rows.get(k).map(|v| (k, v)))
    }

    /// `task_rows(task)`: `[(hour, session, counts)]`, by (hour, session).
    pub fn task_rows(&self, task: &str) -> Vec<(String, String, Counts)> {
        let mut out: Vec<(String, String, Counts)> = self
            .rows_ordered()
            .filter_map(|(k, v)| {
                let (h, s, t, _) = split_key(k);
                (t == task).then(|| (h, s, v.clone()))
            })
            .collect();
        out.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
        out
    }

    /// `session_share(since_s, now)`: `{session: (units, unattributed units, turns)}`.
    pub fn session_share(
        &self,
        since_s: f64,
        now: Option<f64>,
    ) -> BTreeMap<String, (f64, f64, i64)> {
        let floor = now.unwrap_or_else(|| (self.clock)()) - since_s;
        let mut out: BTreeMap<String, (f64, f64, i64)> = BTreeMap::new();
        for (k, v) in self.rows_ordered() {
            let (h, s, t, _) = split_key(k);
            if hour_epoch(&h).is_some_and(|e| (e + 3600) as f64 > floor) {
                let o = out.entry(s).or_insert((0.0, 0.0, 0));
                let u = unit(v);
                o.0 += u;
                o.1 += if t == UNATTRIBUTED { u } else { 0.0 };
                o.2 += v.get(5).copied().unwrap_or(0);
            }
        }
        out
    }
}
