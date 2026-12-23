//! `task_pulse.py run`: each new PM message's strict tag, applied to the
//! trial store.
//!
//! Why: the pulse reads `pm-messages.jsonl` past a stored cursor and must
//! apply each tag once, retry a failed one, and never move the cursor past
//! a failure.
//! What: [`read_lines`] (complete lines past the offset), [`handle`] (one
//! message: reject, dup, orphan, or the dashboard and IL writes) and
//! [`run`] (`cmd_run`: the pass, the seen-set pruned to 7 days, the cursor
//! stopped before the first failed line). Every write goes to the trial
//! store (#12293): rejects, orphans and `pulse-state.json` under it, the
//! dashboard updates to its dashboard log, the IL pulse ops to
//! `pulse-il-ops.jsonl`. Each applied write also updates the in-memory
//! item or ledger, so a later message in the pass sees it as the script's
//! re-read did.
//! Departures (fail closed, #12293): a corrupt `pulse-state.json` is an
//! error (the script restarted at offset 0 with no seen-set and re-applied
//! every tag); a write that fails is status `error`, never skipped, and the
//! pass stops there (the script handled the later lines and only held the
//! cursor; the next pass handles them instead). With no store, a version
//! conflict cannot occur, so there is no `conflict` status.
//! An unreadable ledger is `error` too (#12471 item f), so the cursor holds
//! where the script wrote an orphan and moved on.
//! Test: `pulse_run_matches_python`, `pulse_run_corrupt_state_fails_closed`,
//! `pulse_run_write_failure_holds_the_cursor`.
// #12293: W3d2, the task_pulse port.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use super::drive_io::{append_lines, atomic_write, dumps, gm_iso, num, read_state};
use super::factory::{DashWrite, record_dash_writes};
use super::pulse::{Ledger, Unresolved, epoch_of, iso_m, note_of, plan_dash, resolve, sender_of};
use super::shadow::ShadowRoot;
use super::steer::Item;
use super::tag_pulse::{Parsed, parse_pulse};
use crate::il::json::{Json, obj};
use crate::pystr::{splitlines, strip};
use crate::sha1::sha1_hex;

/// The seen-set keeps a key this long.
pub const SEEN_S: f64 = 7.0 * 86400.0;

/// `read_lines(path, off)`: `(start, end, msg)` for every complete line past
/// `off` that is a JSON object; a shorter file restarts at 0.
///
/// # Errors
/// The read failure (an absent file is no lines).
pub fn read_lines(path: &Path, off: u64) -> Result<Vec<(u64, u64, Json)>, String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(err(e)),
    };
    let size = f.metadata().map_err(err)?.len();
    let off = if size < off { 0 } else { off };
    if size <= off {
        return Ok(Vec::new());
    }
    let mut chunk = Vec::new();
    f.seek(SeekFrom::Start(off))
        .and_then(|_| f.read_to_end(&mut chunk))
        .map_err(err)?;
    let whole = chunk.iter().rposition(|b| *b == b'\n').unwrap_or(0);
    let (mut out, mut pos) = (Vec::new(), off);
    if whole == 0 && chunk.first() != Some(&b'\n') {
        return Ok(out);
    }
    for raw in chunk[..whole].split(|b| *b == b'\n') {
        let end = pos + raw.len() as u64 + 1;
        if let Ok(m @ Json::Obj(_)) = Json::parse(&String::from_utf8_lossy(raw)) {
            out.push((pos, end, m));
        }
        pos = end;
    }
    Ok(out)
}

/// The pass's mutable inputs.
pub struct Pass<'a> {
    /// The dashboard items (updated as writes are applied).
    pub items: Vec<Item>,
    /// The ledger lookup by code.
    pub ledger: &'a mut Ledger<'a>,
    /// IL codes whose ledgers take a pulse note (`il_writable`).
    pub il_writable: &'a dyn Fn(&str) -> bool,
    /// The trial store.
    pub shadow: &'a ShadowRoot,
    /// `--dry-run`.
    pub dry: bool,
    /// Wall time.
    pub now: f64,
    /// Ledger states read this pass, with the pulses applied to them.
    pub ledgers: Vec<(String, Option<Result<Json, String>>)>,
}

impl Pass<'_> {
    fn ledger_of(&mut self, code: &str) -> Option<Result<Json, String>> {
        if let Some((_, s)) = self.ledgers.iter().find(|(c, _)| c == code) {
            return s.clone();
        }
        let s = (self.ledger)(code);
        self.ledgers.push((code.to_owned(), s.clone()));
        s
    }
}

/// One `handle` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The task (`-` for a reject).
    pub task: String,
    /// `applied`, `dry-run`, `unchanged`, `dup`, `rate-limited`,
    /// `stale-msg`, `orphan`, `rejected` or `error`.
    pub status: String,
    /// The detail text.
    pub detail: String,
}

fn out(task: &str, status: &str, detail: &str) -> Outcome {
    Outcome {
        task: task.to_owned(),
        status: status.to_owned(),
        detail: detail.to_owned(),
    }
}

fn append(pass: &Pass<'_>, path: &Path, rec: &Json) -> Result<(), String> {
    if pass.dry {
        return Ok(());
    }
    append_lines(path, &[rec.dump_spaced()])
}

/// Why: one message's tag, applied once.
/// What: `handle(cfg, store, pstate, sender, ts, text)`; `None` for no tag.
/// Test: `pulse_run_matches_python`.
pub fn handle(
    pass: &mut Pass<'_>,
    seen: &mut Json,
    sender: &str,
    ts: f64,
    text: &str,
) -> Option<Outcome> {
    let tag = match parse_pulse(text) {
        Parsed::None => return None,
        Parsed::Reject(reason) => {
            let lines = splitlines(strip(text));
            let line: String = lines
                .last()
                .copied()
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect();
            let rec = obj([
                ("ts", gm_iso(ts).into()),
                ("sender", sender.into()),
                ("reason", reason.as_str().into()),
                ("line", line.into()),
            ]);
            return Some(match append(pass, &pass.shadow.pulse_rejects(), &rec) {
                Ok(()) => out("-", "rejected", &reason),
                Err(e) => out("-", "error", &e),
            });
        }
        Parsed::Ok(t) => t,
    };
    let key = sha1_hex(format!("{sender}|{}", tag.line).as_bytes())[..16].to_owned();
    if seen.get(&key).is_some() {
        return Some(out(&tag.id, "dup", ""));
    }
    let items = pass.items.clone();
    let r = {
        let mut look = |code: &str| pass.ledger_of(code);
        resolve(&items, &mut look, &tag, ts)
    };
    let r = match r {
        Ok(r) => r,
        // #12471: no orphan record; `run` stops the cursor before this line.
        Err(Unresolved::Error(e)) => return Some(out(&tag.id, "error", &e)),
        Err(Unresolved::Orphan(reason)) => {
            let rec = obj([
                ("ts", gm_iso(ts).into()),
                ("sender", sender.into()),
                ("task", tag.id.as_str().into()),
                ("stamp", tag.stamp.clone().map_or(Json::Null, Json::Str)),
                ("reason", reason.as_str().into()),
                (
                    "line",
                    tag.line.chars().take(300).collect::<String>().into(),
                ),
            ]);
            return Some(match append(pass, &pass.shadow.pulse_orphans(), &rec) {
                Ok(()) => out(&tag.id, "orphan", &reason),
                Err(e) => out(&tag.id, "error", &e),
            });
        }
    };
    let (mut steps, mut detail) = (Vec::<String>::new(), String::new());
    if let Some(d) = &r.dash {
        let plan = plan_dash(&d.data, &tag, sender, ts, pass.dry);
        if let Some(patch) = &plan.patch {
            let w = DashWrite {
                op: "update",
                coll: "items",
                id: d.id.clone(),
                version: d.version,
                data: patch.clone(),
            };
            if let Err(e) = record_dash_writes(pass.shadow, &[w]) {
                return Some(out(&tag.id, "error", &e));
            }
            if let Some(it) = pass.items.iter_mut().find(|i| i.id == d.id) {
                for (k, v) in patch.entries() {
                    it.data.set(k, v.clone());
                }
                it.version += 1;
            }
        }
        steps.push(plan.status.to_owned());
        if let Some(rep) = &plan.rep {
            let pct = rep.get("pct").map_or_else(|| "-".to_owned(), Json::py_str);
            let flags: Vec<String> = rep.arr("flags").iter().map(Json::py_str).collect();
            detail = format!("reported {pct}% by {sender}");
            if !flags.is_empty() {
                detail.push_str(&format!(" flags={}", flags.join(",")));
            }
        }
    }
    if let (Some(il), Some(task)) = (&r.il, &r.il_task) {
        let code = il.split('-').next().unwrap_or_default().to_owned();
        let blocked = r.dash.is_some()
            && steps
                .last()
                .is_some_and(|s| s == "rate-limited" || s == "stale-msg");
        if (pass.il_writable)(&code) && !blocked {
            match write_il(pass, &code, il, task, sender, &tag, ts) {
                Ok(s) => steps.push(format!("il:{s}")),
                Err(e) => return Some(out(&tag.id, "error", &e)),
            }
        }
    }
    let status = steps
        .iter()
        .find(|s| *s == "applied" || *s == "dry-run")
        .cloned()
        .or_else(|| {
            steps
                .iter()
                .find(|s| s.starts_with("il:") && *s != "il:unchanged")
                .map(|s| s.rsplit(':').next().unwrap_or_default().to_owned())
        })
        .unwrap_or_else(|| {
            steps
                .first()
                .cloned()
                .unwrap_or_else(|| "unchanged".to_owned())
        });
    if (status == "applied" || status == "unchanged") && !pass.dry {
        seen.set(&key, Json::Float(pass.now));
    }
    let shown = match &r.dash {
        Some(d) if tag.kind == "il" => format!("{} ({})", tag.id, d.id),
        _ => tag.id.clone(),
    };
    let detail = if detail.is_empty() {
        steps.join(",")
    } else {
        detail
    };
    Some(out(&shown, &status, &detail))
}

/// `write_il`: one `pulse` op to the trial IL log, applied to the read state.
fn write_il(
    pass: &mut Pass<'_>,
    code: &str,
    id: &str,
    task: &Json,
    sender: &str,
    tag: &super::tag_pulse::Pulse,
    ts: f64,
) -> Result<&'static str, String> {
    let note = note_of(sender, tag);
    if task.get("pulse").and_then(Json::as_str) == Some(note.as_str()) {
        return Ok("unchanged");
    }
    if pass.dry {
        return Ok("dry-run");
    }
    let op = obj([
        ("ledger", code.into()),
        ("op", "pulse".into()),
        ("id", id.into()),
        ("note", note.as_str().into()),
        ("last_msg_at", iso_m(ts).into()),
    ]);
    append_lines(&pass.shadow.dir().join("pulse-il-ops.jsonl"), &[dumps(&op)])?;
    if let Some((_, Some(Ok(state)))) = pass.ledgers.iter_mut().find(|(c, _)| c == code)
        && let Some(tasks) = state.arr_mut("tasks")
        && let Some(t) = tasks.iter_mut().find(|t| t.s("id") == id)
    {
        t.set("pulse", note.as_str());
        t.set("last_msg_at", iso_m(ts));
    }
    Ok("applied")
}

/// `load_pstate`: `{"offset": 0, "seen": {}}` when absent.
///
/// # Errors
/// An unreadable or corrupt state (the script started over).
pub fn load_state(shadow: &ShadowRoot) -> Result<Json, String> {
    let p = shadow.pulse_state();
    let mut st = match read_state(&p)? {
        Some(s @ Json::Obj(_)) => s,
        Some(_) => return Err(format!("{}: not an object", p.display())),
        None => Json::Obj(Vec::new()),
    };
    if st.get("offset").is_none() {
        st.set("offset", Json::Int(0));
    }
    if st.get("seen").is_none() {
        st.set("seen", Json::Obj(Vec::new()));
    }
    if st.get("offset").and_then(num).is_none() || !matches!(st.get("seen"), Some(Json::Obj(_))) {
        return Err(format!("{}: bad offset or seen", p.display()));
    }
    Ok(st)
}

/// Why: the pass over new messages, applied once, retried after a failure.
/// What: `cmd_run(cfg, text, sender)`: with `text`, one hand-back at `now`;
/// else the lines of `<inbox>/pm-messages.jsonl` past the stored offset.
/// The offset moves to the end of the last line before the first `error`;
/// the state is saved unless `dry`.
/// Test: `pulse_run_matches_python`, `pulse_run_write_failure_holds_the_cursor`.
///
/// # Errors
/// [`load_state`], [`read_lines`] or the state save.
pub fn run(
    pass: &mut Pass<'_>,
    inbox: &Path,
    text: Option<(&str, &str)>,
) -> Result<Vec<Outcome>, String> {
    let mut st = load_state(pass.shadow)?;
    let mut seen = st.get("seen").cloned().unwrap_or(Json::Obj(Vec::new()));
    let mut results = Vec::new();
    if let Some((text, sender)) = text {
        let now = pass.now;
        results.extend(handle(pass, &mut seen, sender, now, text));
    } else {
        let off = st.get("offset").and_then(num).unwrap_or(0.0) as u64;
        let lines = read_lines(&inbox.join("pm-messages.jsonl"), off)?;
        let mut safe = None;
        for (_, end, m) in &lines {
            let ts = epoch_of(m.get("ts")).unwrap_or(pass.now);
            let body = m
                .get("text")
                .filter(|v| v.truthy())
                .map_or_else(String::new, Json::py_str);
            let r = handle(pass, &mut seen, &sender_of(m), ts, &body);
            let failed = r.as_ref().is_some_and(|r| r.status == "error");
            results.extend(r);
            // #12293: the cursor never moves past a line whose write failed.
            if failed {
                break;
            }
            safe = Some(*end);
        }
        if let Some(s) = safe {
            st.set("offset", Json::Int(s as i64));
        }
    }
    let now = pass.now;
    let kept: Vec<(String, Json)> = seen
        .entries()
        .iter()
        .filter(|(_, v)| num(v).is_some_and(|t| now - t < SEEN_S))
        .cloned()
        .collect();
    st.set("seen", Json::Obj(kept));
    if !pass.dry {
        atomic_write(&pass.shadow.pulse_state(), &dumps(&st))?;
    }
    Ok(results)
}
