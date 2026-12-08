//! `task_ingest.Ingest`: transcripts into the trial `tasks.db`, one
//! transaction per file.
//!
//! Why: each LLM response is stored once with its task resolved at write
//! time, so the Tasks view reads SQL only (aq-T5h); the writer is ported now
//! and writes only the trial store until the poller flip (#12292 item 3).
//! What: [`Ingest::file`] (from the stored byte cursor: rows, file row and
//! cursor land together; a subagent whose hand-back changed has its stored
//! rows judged again), [`Ingest::sweep`], [`Ingest::siblings`],
//! [`Ingest::reattribute`], [`Ingest::backfill_usage`], [`Ingest::settle`]
//! (the context signature) and [`Ingest::stats`]. Every store failure is an
//! error; a cursor never moves past rows that were not written (#12292
//! item 5). A rejudge runs as two transactions under the ingest [`Lock`]:
//! rows first with the old `files.ret`, then `ret`, the changed rows and
//! the cursor, so a crash between them leaves the hand-back still to judge.
//! Test: `ingest_file_matches_python`, `ingest_store_failure_keeps_the_cursor`
//! (tests/tasks_track_ingest.rs).
//!
//! [`Lock`]: super::ingest_db::Lock
// #12292: W3d1, the task_ingest writer side.

use std::io::Write;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::ingest_db::{Db, opt_lit};
use super::ingest_scan::{Sticky, agent_head, bound_stamp, last_return, scan_bytes, tool_use_id};
use super::resolve::{MISMATCH, MISSING, Message, Resolver, UNVERIFIED};
use super::sweep_progress::Progress;
use crate::commit_hooks::tasks_db::{lit, real};

/// `HORIZON_DAYS`: the default window.
pub const HORIZON_DAYS: i64 = 60;
/// `BUCKETS`: never credited to a task.
pub const BUCKETS: [&str; 3] = [UNVERIFIED, MISSING, MISMATCH];

const UPSERT_HEAD: &str = "INSERT INTO msgs(msg_id, file_id, task_id, col, raw_task, origin, ts, out_tokens, in_tokens, cache_read, cache_write, model, src) VALUES";
const UPSERT_TAIL: &str = "ON CONFLICT(msg_id) DO UPDATE SET out_tokens = max(out_tokens, excluded.out_tokens), in_tokens = max(in_tokens, excluded.in_tokens), cache_read = max(cache_read, excluded.cache_read), cache_write = max(cache_write, excluded.cache_write), model = coalesce(model, excluded.model);";

fn s(r: &Map<String, Value>, k: &str) -> Option<String> {
    r.get(k).and_then(Value::as_str).map(str::to_owned)
}

fn f(r: &Map<String, Value>, k: &str) -> Option<f64> {
    r.get(k).and_then(Value::as_f64)
}

/// `os.stat(path).st_mtime`: seconds plus nanoseconds times 1e-9.
fn mtime(m: &std::fs::Metadata) -> f64 {
    m.mtime() as f64 + m.mtime_nsec() as f64 * 1e-9
}

/// `_tx_root(path)`: the Claude projects root above a transcript.
fn tx_root(path: &Path) -> PathBuf {
    let up = if path.to_string_lossy().contains("/subagents/") {
        4
    } else {
        2
    };
    path.ancestors()
        .nth(up)
        .map_or_else(PathBuf::new, Path::to_path_buf)
}

/// The sorted `agent-*.jsonl` files of `<dir>/subagents`.
fn agent_files(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir.join("subagents"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy())
            .is_some_and(|n| n.starts_with("agent-") && n.ends_with(".jsonl"))
    });
    v.sort();
    v
}

/// `path[:-len(".jsonl")]`.
fn stem(path: &Path) -> PathBuf {
    let p = path.to_string_lossy();
    PathBuf::from(p.strip_suffix(".jsonl").unwrap_or(&p))
}

/// The ingest of one run.
#[derive(Debug)]
pub struct Ingest {
    db: Db,
    res: Resolver,
    now: f64,
    min_ts: f64,
}

impl Ingest {
    /// `Ingest(conn, store, il_dir, now, horizon)` with its resolver built.
    pub fn new(db: Db, res: Resolver, now: f64, horizon_days: i64) -> Self {
        Self {
            db,
            res,
            now,
            min_ts: now - (horizon_days * 86400) as f64,
        }
    }

    /// Why: `file(path)`: bring one transcript up to date.
    /// What: see the module doc. `Ok(0)` when the file is unchanged or
    /// cannot be read (the cursor stays).
    /// Test: `ingest_file_matches_python`.
    ///
    /// # Errors
    /// A store read or write failed; nothing of this file was committed.
    pub fn file(&mut self, path: &Path) -> Result<usize, String> {
        let Ok(st) = std::fs::metadata(path) else {
            return Ok(0);
        };
        let (size, mt) = (st.len(), mtime(&st));
        let p = path.to_string_lossy().into_owned();
        let cur = self
            .db
            .query(&format!(
                "SELECT offset, size, mtime, sticky_task, sticky_ts FROM cursors WHERE path={}",
                lit(&p)
            ))?
            .into_iter()
            .next();
        if let Some(c) = &cur
            && c.get("size").and_then(Value::as_u64) == Some(size)
            && f(c, "mtime") == Some(mt)
        {
            return Ok(0);
        }
        let kind = if p.contains("/subagents/") {
            "agent"
        } else {
            "main"
        };
        let root = tx_root(path);
        let rel: Vec<String> = path
            .strip_prefix(&root)
            .map(|r| r.iter().map(|c| c.to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        let project = rel.first().cloned().unwrap_or_default();
        let session = rel
            .get(1)
            .map(|s| s.replace(".jsonl", ""))
            .unwrap_or_default();
        let stored_off = cur
            .as_ref()
            .and_then(|c| c.get("offset"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let off = if cur.is_some() && size >= stored_off {
            stored_off
        } else {
            0
        };
        let mut sticky = match (&cur, off) {
            (Some(c), o) if o > 0 => Sticky {
                task: s(c, "sticky_task"),
                ts: f(c, "sticky_ts"),
            },
            _ => Sticky::default(),
        };
        let frow = self
            .db
            .query(&format!(
                "SELECT id, agent, what, agent_task, ret, tm FROM files WHERE path={}",
                lit(&p)
            ))?
            .into_iter()
            .next();
        let old_ret = frow.as_ref().filter(|_| off > 0).and_then(|r| s(r, "ret"));
        let mut ret = old_ret.clone();
        let (task, agent, what) = match (&frow, kind) {
            (_, "main") => (None, String::new(), String::new()),
            (Some(r), _) if off > 0 => (
                s(r, "agent_task"),
                s(r, "agent").unwrap_or_default(),
                s(r, "what").unwrap_or_default(),
            ),
            _ => agent_head(path),
        };
        let data = match read_from(path, off) {
            Ok(d) => d,
            Err(_) => return Ok(0),
        };
        let (used, rows) = scan_bytes(&mut sticky, &data, kind, task.as_deref(), self.min_ts);
        let (mut tuid, mut stamp) = (None, None);
        if kind == "agent" {
            if let Some(new) = last_return(&data[..used]) {
                ret = Some(new);
            }
            tuid = tool_use_id(path);
            stamp = bound_stamp(path);
        }
        let tm = if rows.is_empty() {
            String::new()
        } else {
            self.res.tm(&project)
        };
        let rejudge = kind == "agent" && ret != old_ret;
        let fid_sql = format!("(SELECT id FROM files WHERE path={})", lit(&p));
        let mut sql = String::new();
        if !rows.is_empty() {
            let transcript = std::iter::once("projects")
                .chain(rel.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join("/");
            // #12292: on a rejudge `ret` lands with the cursor, in the second transaction.
            let ret_now = if rejudge {
                frow.as_ref().and_then(|r| s(r, "ret"))
            } else {
                ret.clone()
            };
            sql.push_str(&format!(
                "INSERT OR IGNORE INTO files(path, project, session, kind) VALUES({}, {}, {}, {});\nUPDATE files SET agent={}, what={}, tm={}, transcript={}, agent_task={}, ret={} WHERE path={};\n",
                lit(&p), lit(&project), lit(&session), lit(kind),
                lit(if kind == "agent" { agent.as_str() } else { "PM main" }), lit(&what), lit(&tm), lit(&transcript),
                opt_lit(task.as_deref()), opt_lit(ret_now.as_deref()), lit(&p)
            ));
            let mut vals = Vec::new();
            for r in &rows {
                let m = Message {
                    project: &project,
                    tm: &tm,
                    raw: r.raw.as_deref(),
                    origin: Some(r.origin),
                    ts: r.ts,
                    kind,
                    ret: ret.as_deref(),
                    tuid: tuid.as_deref(),
                    stamp: stamp.as_deref(),
                };
                let (pm, col, src) = self.res.resolve(&m);
                vals.push(format!(
                    "({}, {fid_sql}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {}, {})",
                    lit(&r.mid),
                    lit(&pm),
                    opt_lit(col.as_deref()),
                    opt_lit(r.raw.as_deref()),
                    lit(r.origin),
                    real(r.ts),
                    r.out,
                    r.usage[0],
                    r.usage[1],
                    r.usage[2],
                    lit(&r.model),
                    lit(&src)
                ));
            }
            sql.push_str(&format!(
                "{UPSERT_HEAD} {} {UPSERT_TAIL}\n",
                vals.join(",\n")
            ));
        }
        let cursor = format!(
            "INSERT OR REPLACE INTO cursors(path, offset, size, mtime, sticky_task, sticky_ts) VALUES({}, {}, {size}, {}, {}, {});\n",
            lit(&p),
            off + used as u64,
            real(mt),
            opt_lit(sticky.task.as_deref()),
            sticky.ts.map_or_else(|| "NULL".to_owned(), real)
        );
        if !rejudge {
            sql.push_str(&cursor);
            self.db.exec(&sql)?;
            return Ok(rows.len());
        }
        if !sql.is_empty() {
            self.db.exec(&sql)?;
        }
        let mut second = format!(
            "UPDATE files SET ret={} WHERE path={};\n",
            opt_lit(ret.as_deref()),
            lit(&p)
        );
        second.push_str(
            &self
                .reresolve(&format!("f.path = {}", lit(&p)), Some((&p, ret.as_deref())))?
                .0,
        );
        second.push_str(&cursor);
        self.db.exec(&second)?;
        Ok(rows.len())
    }

    /// The `UPDATE`s for the stored rows under `filter` whose resolution
    /// changed (`_reresolve`, not yet applied). `pending` is a file whose
    /// new `ret` the same transaction writes first: its rows are judged
    /// with that `ret`, as the script's in-transaction read sees it.
    fn reresolve(
        &mut self,
        filter: &str,
        pending: Option<(&str, Option<&str>)>,
    ) -> Result<(String, usize), String> {
        let rows = self.db.query(&format!(
            "SELECT m.msg_id, f.project, f.tm, m.raw_task, m.origin, m.ts, m.task_id, m.col, m.src, f.kind, f.ret, f.path FROM msgs m JOIN files f ON f.id = m.file_id WHERE {filter}"
        ))?;
        let (mut out, mut n) = (String::new(), 0);
        let mut tuids: std::collections::BTreeMap<String, (Option<String>, Option<String>)> =
            std::collections::BTreeMap::new();
        for r in rows {
            let path = s(&r, "path").unwrap_or_default();
            let kind = s(&r, "kind").unwrap_or_default();
            if kind == "agent" && !tuids.contains_key(&path) {
                let pp = Path::new(&path);
                tuids.insert(path.clone(), (tool_use_id(pp), bound_stamp(pp)));
            }
            let (tuid, stamp) = tuids.get(&path).cloned().unwrap_or_default();
            let (project, tm) = (
                s(&r, "project").unwrap_or_default(),
                s(&r, "tm").unwrap_or_default(),
            );
            let (raw, origin) = (s(&r, "raw_task"), s(&r, "origin"));
            let ret = match pending {
                Some((pp, ret)) if pp == path => ret.map(str::to_owned),
                _ => s(&r, "ret"),
            };
            let m = Message {
                project: &project,
                tm: &tm,
                raw: raw.as_deref(),
                origin: origin.as_deref(),
                ts: f(&r, "ts").unwrap_or(0.0),
                kind: &kind,
                ret: ret.as_deref(),
                tuid: tuid.as_deref(),
                stamp: stamp.as_deref(),
            };
            let (pm, col, src) = self.res.resolve(&m);
            let old = (
                s(&r, "task_id").unwrap_or_default(),
                s(&r, "col"),
                s(&r, "src").unwrap_or_default(),
            );
            if (pm.as_str(), col.as_deref(), src.as_str())
                != (old.0.as_str(), old.1.as_deref(), old.2.as_str())
            {
                n += 1;
                out.push_str(&format!(
                    "UPDATE msgs SET task_id={}, col={}, src={} WHERE msg_id={};\n",
                    lit(&pm),
                    opt_lit(col.as_deref()),
                    lit(&src),
                    lit(&s(&r, "msg_id").unwrap_or_default())
                ));
            }
        }
        Ok((out, n))
    }

    /// Why: `reattribute(days)`: re-run the resolution over the stored window.
    /// What: the rows of the last `days` days whose `(task_id, col, src)`
    /// changed are updated in one transaction; answers how many.
    /// Test: `ingest_file_matches_python`.
    ///
    /// # Errors
    /// A store read or write failed; nothing was changed.
    pub fn reattribute(&mut self, days: i64) -> Result<usize, String> {
        let since = self.now - (days * 86400) as f64;
        let (sql, n) = self.reresolve(&format!("m.ts >= {}", real(since)), None)?;
        if n > 0 {
            self.db.exec(&sql)?;
        }
        Ok(n)
    }

    /// Why: `sweep(root, days, deep)`: every transcript under `root`
    /// modified in the last `days` days; `deep=false` lists subagent files
    /// only under the mains that moved. Files are taken in path order.
    /// What: a file that fails is reported in [`Swept::failed`] with its
    /// cursor unmoved, and the sweep goes on to the rest, so one bad file
    /// never starves every file after it (#12292). The fresh files are
    /// listed first, so `progress` gets their count, then a line as they
    /// are read (`sweep_progress`, #12497).
    /// Test: `cli_sweep_reports_a_failing_file_and_ingests_the_rest`,
    /// `cli_sweep_prints_progress_on_stderr_only`.
    pub fn sweep(&mut self, root: &Path, days: i64, deep: bool, progress: &mut dyn Write) -> Swept {
        let since = self.now - (days * 86400) as f64;
        let fresh = |p: &Path| std::fs::metadata(p).is_ok_and(|m| mtime(&m) >= since);
        let mut files = Vec::new();
        let mut subs = Vec::new();
        for pd in visible(root) {
            for e in visible(&pd) {
                if e.to_string_lossy().ends_with(".jsonl") && fresh(&e) {
                    files.push(e.clone());
                    if !deep {
                        subs.extend(agent_files(&stem(&e)));
                    }
                }
                if deep {
                    subs.extend(agent_files(&e));
                }
            }
        }
        // #12497: mains in path order, then their subagent files, as before.
        files.extend(subs.into_iter().filter(|p| fresh(p)));
        let mut p = Progress::start(progress, files.len());
        let mut out = Swept::default();
        for path in files {
            let r = self.file(&path);
            p.step(*r.as_ref().unwrap_or(&0));
            out.take(&path, r);
        }
        p.finish();
        out
    }

    /// `siblings(path)`: the transcript plus its session's subagent files.
    pub fn siblings(path: &Path) -> Vec<PathBuf> {
        let mut out = vec![path.to_path_buf()];
        if !path.to_string_lossy().contains("/subagents/") {
            out.extend(agent_files(&stem(path)));
        }
        out
    }

    /// Why: `backfill_usage(days)`: fill the usage columns of rows stored
    /// before they existed.
    /// What: drops the cursor of every existing transcript holding a
    /// model-NULL row in the window, then reads those files again.
    /// Test: `ingest_file_matches_python`.
    ///
    /// # Errors
    /// As [`Ingest::file`].
    pub fn backfill_usage(&mut self, days: i64) -> Result<usize, String> {
        let since = self.now - (days * 86400) as f64;
        let paths: Vec<String> = self
            .db
            .query(&format!(
                "SELECT DISTINCT f.path FROM msgs m JOIN files f ON f.id = m.file_id WHERE m.model IS NULL AND m.ts >= {}",
                real(since)
            ))?
            .iter()
            .filter_map(|r| s(r, "path"))
            .filter(|p| Path::new(p).exists())
            .collect();
        if !paths.is_empty() {
            let sql: String = paths
                .iter()
                .map(|p| format!("DELETE FROM cursors WHERE path={};\n", lit(p)))
                .collect();
            self.db.exec(&sql)?;
        }
        let mut n = 0;
        for p in paths {
            n += self.file(Path::new(&p))?;
        }
        Ok(n)
    }

    /// Why: `settle()`: after an ingest, re-resolve the stored window when
    /// the context changed since the last run.
    /// What: compares `meta.ctx_sig` with [`Resolver::sig`]; a different
    /// stored sig re-attributes [`HORIZON_DAYS`]; the new sig is stored.
    /// Test: `ingest_file_matches_python`.
    ///
    /// # Errors
    /// A store read or write failed.
    pub fn settle(&mut self) -> Result<usize, String> {
        let old = self
            .db
            .query("SELECT val FROM meta WHERE key='ctx_sig'")?
            .first()
            .and_then(|r| s(r, "val"));
        let sig = self.res.sig();
        let mut n = 0;
        if old.is_some_and(|o| !o.is_empty() && o != sig) {
            n = self.reattribute(HORIZON_DAYS)?;
        }
        self.db.exec(&format!(
            "INSERT OR REPLACE INTO meta(key, val) VALUES('ctx_sig', {});",
            lit(&sig)
        ))?;
        Ok(n)
    }

    /// `--stats`: `{"msgs", "files", "tokens", "pm_events", <bucket>:
    /// {"msgs", "tokens"}}` in the script's key order and spacing. The
    /// PM-event writer behind `PM_EVENTS=on` is not ported: the port reads
    /// no `PM_EVENTS` and ingests as the script does with it unset.
    ///
    /// # Errors
    /// A store read failed.
    pub fn stats(db: &Db) -> Result<String, String> {
        let one = |sql: &str| -> Result<i64, String> {
            Ok(db
                .query(sql)?
                .first()
                .and_then(|r| r.get("v"))
                .and_then(Value::as_i64)
                .unwrap_or(0))
        };
        let mut parts = vec![
            format!("\"msgs\": {}", one("SELECT count(*) AS v FROM msgs")?),
            format!("\"files\": {}", one("SELECT count(*) AS v FROM files")?),
            format!(
                "\"tokens\": {}",
                one("SELECT coalesce(sum(out_tokens),0) AS v FROM msgs")?
            ),
            // #12294: printed whether or not PM_EVENTS is on.
            format!("\"pm_events\": {}", db.pm_event_stats()?),
        ];
        for b in BUCKETS {
            let r = db.query(&format!(
                "SELECT count(*) AS n, coalesce(sum(out_tokens),0) AS t FROM msgs WHERE src={}",
                lit(b)
            ))?;
            let g = |k: &str| {
                r.first()
                    .and_then(|x| x.get(k))
                    .and_then(Value::as_i64)
                    .unwrap_or(0)
            };
            parts.push(format!(
                "\"{b}\": {{\"msgs\": {}, \"tokens\": {}}}",
                g("n"),
                g("t")
            ));
        }
        Ok(format!("{{{}}}", parts.join(", ")))
    }
}

/// What [`Ingest::sweep`] did: rows ingested and the files that failed.
// #12292: a failing file is reported, never the end of the sweep.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    /// Messages ingested from the files that succeeded.
    pub rows: usize,
    /// Each failing file with its error text; its cursor did not move.
    pub failed: Vec<(PathBuf, String)>,
}

impl Swept {
    fn take(&mut self, path: &Path, r: Result<usize, String>) {
        match r {
            Ok(n) => self.rows += n,
            Err(e) => self.failed.push((path.to_path_buf(), e)),
        }
    }
}

/// The non-hidden entries of `dir`, sorted (`glob`'s `*`).
fn visible(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    v.retain(|p| {
        !p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
    });
    v.sort();
    v
}

/// The bytes of `path` from `off` to the end.
fn read_from(path: &Path, off: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut fh = std::fs::File::open(path)?;
    fh.seek(SeekFrom::Start(off))?;
    let mut data = Vec::new();
    fh.read_to_end(&mut data)?;
    Ok(data)
}
