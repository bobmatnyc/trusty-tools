//! The clear signals S1-S5 for each schedule entry (#12294).
//!
//! Why: the decision of which sessions are clear candidates is mechanical
//! and must match the script's, threshold for threshold.
//! What: [`evaluate_session`] reads one session (registry, transcript, IL,
//! `ctx-cycle.jsonl`) and returns its candidates and calibration row,
//! updating the debounce state; [`evaluate`] runs every entry, printing a
//! caught error per session and going on. Threshold lookups and checks run
//! in the script's short-circuit order, so a bad value fails where it fails there.
//! Test: `ctxwatch_goldens_replay_against_the_port` (S1-S5 threshold cases).

use std::path::{Path, PathBuf};

use super::{
    CtxWatchError, Thresholds, Warn, floordiv, iso, last_turn, num, parse_iso_value, proxy_stale,
    py_str, read_il, registry_entry, thresholds_for, transcript_ctx_use, transcript_for,
};
use crate::il::json::Json;
use crate::pyjson_file::decode_error;

/// The files one evaluation reads and writes (`paths()`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// `IL_SCHEDULE`, else `<root>/local/il-schedule.json`.
    pub schedule: PathBuf,
    /// `<inbox>/ctx-watch-state.json`, the debounce state.
    pub state: PathBuf,
    /// `CTX_PROXY_LOG`, else `<root>/local/usage/ctx-proxy.jsonl`.
    pub proxy: PathBuf,
    /// `CTX_CYCLE_JSONL`, else `<root>/local/usage/ctx-cycle.jsonl`.
    pub cycle_jsonl: PathBuf,
    /// `SESSIONS_DIR`: Claude Code's live session registry.
    pub sessions_dir: PathBuf,
    /// `TRANSCRIPT_BASE`: Claude Code's transcript folders.
    pub transcripts: PathBuf,
}

/// What an evaluation reads besides the files.
pub struct Reads<'a> {
    /// The paths.
    pub paths: &'a Paths,
    /// `os.kill(pid, 0)` succeeds or fails with EPERM.
    pub alive: &'a dyn Fn(i64) -> bool,
    /// One stderr line per call.
    pub warn: Warn<'a>,
}

/// One clear candidate (`cand(...)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// The tmux session.
    pub session: String,
    /// `S1`..`S5`.
    pub signal: &'static str,
    /// `clear`, `ask-boundary` or `report`.
    pub action: &'static str,
    /// The context in tokens.
    pub ctx: i64,
    /// The dedup key.
    pub fingerprint: String,
    /// The human line.
    pub detail: String,
}

impl Candidate {
    /// The script's dict, keys in its order.
    pub fn to_json(&self) -> Json {
        Json::Obj(vec![
            ("session".into(), Json::Str(self.session.clone())),
            ("signal".into(), Json::Str(self.signal.into())),
            ("action".into(), Json::Str(self.action.into())),
            ("ctx".into(), Json::Int(self.ctx)),
            ("fingerprint".into(), Json::Str(self.fingerprint.clone())),
            ("detail".into(), Json::Str(self.detail.clone())),
        ])
    }
}

/// One calibration row of `ctx-proxy.jsonl` (never a trigger).
#[derive(Debug, Clone, PartialEq)]
pub struct ProxyRow {
    /// `iso(now)`.
    pub ts: String,
    /// The tmux session.
    pub session: String,
    /// The context in tokens.
    pub ctx: i64,
    /// The IL `boundary_at`, as stored (`null` when absent).
    pub boundary_at: Json,
    /// The valid self-reported stale share, as stored (`null` when none).
    pub reported_stale: Json,
    /// [`proxy_stale`].
    pub proxy_stale: Option<i64>,
    /// Whether `state.json` read as an object.
    pub il_readable: bool,
    /// The signals that fired.
    pub fired: Vec<&'static str>,
}

impl ProxyRow {
    /// The script's dict, keys in its order.
    pub fn to_json(&self) -> Json {
        Json::Obj(vec![
            ("ts".into(), Json::Str(self.ts.clone())),
            ("session".into(), Json::Str(self.session.clone())),
            ("ctx".into(), Json::Int(self.ctx)),
            ("boundary_at".into(), self.boundary_at.clone()),
            ("reported_stale".into(), self.reported_stale.clone()),
            (
                "proxy_stale".into(),
                self.proxy_stale.map_or(Json::Null, Json::Int),
            ),
            ("method".into(), Json::Str("pre-boundary-share".into())),
            ("il_readable".into(), Json::Bool(self.il_readable)),
            (
                "fired".into(),
                Json::Arr(self.fired.iter().map(|s| Json::Str((*s).into())).collect()),
            ),
        ])
    }
}

/// `cleared_since(cycle_jsonl, session, epoch)`: `ctx-cycle.jsonl` holds a
/// successful live clear of `session` at or after `epoch`.
///
/// #12294: malformed lines are still skipped but warn once per read, a line
/// that is not an object is skipped with them (the script crashes), and an
/// unreadable file other than a missing one warns (the script is silent).
///
/// # Errors
/// `UnicodeDecodeError` (caught) for bytes past the last match that are not
/// UTF-8. Known gap: Python decodes in chunks, so its byte position can differ.
pub fn cleared_since(
    cycle_jsonl: &Path,
    session: &str,
    epoch: f64,
    warn: Warn<'_>,
) -> Result<bool, CtxWatchError> {
    let bytes = match std::fs::read(cycle_jsonl) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        // #12294: departure: the script is silent.
        Err(e) => {
            warn(&format!(
                "ctx-watch: warning: {} is unreadable ({e}); no clear counted",
                cycle_jsonl.display()
            ));
            return Ok(false);
        }
    };
    let (valid, bad) = match std::str::from_utf8(&bytes) {
        Ok(t) => (t, None),
        Err(e) => {
            let upto = bytes[..e.valid_up_to()]
                .iter()
                .rposition(|b| *b == b'\n')
                .map_or(0, |p| p + 1);
            let text = std::str::from_utf8(&bytes[..upto]).unwrap_or_default();
            (text, Some(decode_error(&bytes, &e)))
        }
    };
    let text = crate::writers::universal_newlines(valid.to_owned());
    let mut skipped = 0;
    let mut hit = false;
    for line in text.split_inclusive('\n') {
        let Ok(r) = Json::parse(line.trim_matches([' ', '\t', '\n', '\r'])) else {
            skipped += usize::from(!line.trim().is_empty());
            continue;
        };
        // #12294: departure: the script crashes (AttributeError) on a non-object line.
        if !matches!(r, Json::Obj(_)) {
            skipped += 1;
            continue;
        }
        let exit0 = r.get("exit").and_then(num) == Some(0.0);
        if r.get("session").and_then(Json::as_str) == Some(session)
            && exit0
            && r.get("live").is_some_and(Json::truthy)
            && parse_iso_value(r.get("ts")).unwrap_or(0.0) >= epoch
        {
            hit = true;
            break;
        }
    }
    if skipped > 0 {
        warn(&format!(
            "ctx-watch: warning: {} has {skipped} line(s) that are not JSON objects; skipped",
            cycle_jsonl.display()
        ));
    }
    match (hit, bad) {
        (false, Some(text)) => Err(CtxWatchError::Caught {
            class: "UnicodeDecodeError".into(),
            text,
        }),
        _ => Ok(hit),
    }
}

/// The entry's `signals` set; `None` means every signal.
fn signals(entry: &Json) -> Result<Option<Vec<String>>, CtxWatchError> {
    Ok(match entry.get("signals") {
        Some(v) if !v.truthy() => None,
        None => None,
        Some(Json::Arr(a)) => Some(
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect(),
        ),
        Some(Json::Str(s)) => Some(s.chars().map(String::from).collect()),
        Some(Json::Obj(m)) => Some(m.iter().map(|(k, _)| k.clone()).collect()),
        Some(other) => {
            return Err(CtxWatchError::type_error(format!(
                "signals is not iterable: {}",
                other.dump()
            )));
        }
    })
}

/// `int(x)` of a float, as text.
fn int_text(x: f64) -> String {
    (x.trunc() as i64).to_string()
}

/// The object under `key` of the debounce state, inserted when missing.
fn slot<'a>(wstate: &'a mut Json, key: &str) -> Result<&'a mut Json, CtxWatchError> {
    if !matches!(wstate, Json::Obj(_)) {
        return Err(CtxWatchError::Fatal {
            class: "AttributeError",
            text: "the debounce state is not a JSON object".into(),
        });
    }
    if wstate.get(key).is_none() {
        wstate.set(key, Json::Obj(Vec::new()));
    }
    match wstate.get_mut(key) {
        Some(v @ Json::Obj(_)) => Ok(v),
        _ => Err(CtxWatchError::Fatal {
            class: "AttributeError",
            text: format!("debounce state {key} is not a JSON object"),
        }),
    }
}

/// `evaluate_session(entry, sched, now, wstate)`: the candidates of one
/// session plus its proxy row (`None` when the session has no live
/// registry entry, transcript or assistant usage). Updates `wstate`.
///
/// # Errors
/// [`CtxWatchError::Caught`] for what the script's `evaluate` catches,
/// [`CtxWatchError::Fatal`] for what stops it.
pub fn evaluate_session(
    entry: &Json,
    sched: &Json,
    now: f64,
    wstate: &mut Json,
    r: &Reads<'_>,
) -> Result<(Vec<Candidate>, Option<ProxyRow>), CtxWatchError> {
    let name = match entry.get("name") {
        None => return Err(CtxWatchError::key("name")),
        Some(Json::Str(s)) => s.clone(),
        Some(other) => {
            return Err(CtxWatchError::type_error(format!(
                "name is not a string: {}",
                other.dump()
            )));
        }
    };
    let th: Thresholds = thresholds_for(sched, entry)?;
    let sig = signals(entry)?;
    let on = |s: &str| sig.as_ref().is_none_or(|v| v.iter().any(|x| x == s));
    let Some(reg) = registry_entry(&name, &r.paths.sessions_dir, r.alive, r.warn) else {
        return Ok((Vec::new(), None));
    };
    let sid = match reg.get("sessionId") {
        None => String::new(),
        Some(Json::Str(s)) => s.clone(),
        Some(other) => {
            return Err(CtxWatchError::type_error(format!(
                "sessionId is not a string: {}",
                other.dump()
            )));
        }
    };
    let Some(tpath) = transcript_for(&sid, &r.paths.transcripts)? else {
        return Ok((Vec::new(), None));
    };
    let Some(turn) = last_turn(&tpath, r.warn)? else {
        return Ok((Vec::new(), None));
    };
    let (ctx, last_ts) = (turn.ctx, turn.ts);
    let (il, il_ok) = read_il(entry, r.warn)?;
    let agents = il.get("agents").is_some_and(Json::truthy);
    let bnd = parse_iso_value(il.get("boundary_at"));
    let cu = match il.get("ctx_use") {
        Some(c @ Json::Obj(m)) if !m.is_empty() => Some(c.clone()),
        _ => transcript_ctx_use(&tpath, r.warn)?,
    };
    let cu_at = cu.as_ref().and_then(|c| parse_iso_value(c.get("at")));
    // A self-report older than the boundary is ignored (spec section 7).
    let cu_valid = matches!((cu_at, bnd), (Some(a), Some(b)) if a >= b)
        && cu.as_ref().is_some_and(Json::truthy);
    let reported_stale = match (&cu, cu_valid) {
        (Some(c), true) => c.get("stale").cloned().unwrap_or(Json::Null),
        _ => Json::Null,
    };
    let at_boundary = match (bnd, last_ts) {
        (Some(b), Some(t)) => t <= b + th.num("boundary_slack_s")?,
        _ => false,
    };
    let idle = last_ts.map(|t| (now - t).max(0.0));
    let consumed = match bnd {
        Some(b) => cleared_since(&r.paths.cycle_jsonl, &name, b, r.warn)?,
        None => false,
    };
    let bkey = match il.get("boundary_at") {
        Some(v) if v.truthy() => py_str(Some(v)),
        _ => "none".to_owned(),
    };
    let k = ctx.div_euclid(1000);
    let ge = |key: &str| th.num(key).map(|t| ctx as f64 >= t);
    let mut out = Vec::new();
    let mut cand = |signal, detail: String, action, fingerprint: String| {
        out.push(Candidate {
            session: name.clone(),
            signal,
            action,
            ctx,
            fingerprint,
            detail,
        });
    };
    if on("S1")
        && cu_valid
        && at_boundary
        && !consumed
        && ge("floor_ctx")?
        && !matches!(reported_stale, Json::Null)
    {
        let rs = num(&reported_stale).ok_or_else(|| {
            CtxWatchError::type_error(format!("stale is not a number: {}", reported_stale.dump()))
        })?;
        if rs >= th.num("stale_pct")? {
            let shown = py_str(Some(&reported_stale));
            cand(
                "S1",
                format!("boundary {bkey}, ctx {k}k, self-reported stale {shown}%"),
                "clear",
                format!("S1|{name}|{bkey}"),
            );
        }
    }
    if on("S2") && ge("approach_ctx")? && !consumed {
        let s2 = slot(wstate, "s2_last")?;
        let last = match s2.get(&name) {
            None => 0.0,
            Some(v) => num(v).ok_or_else(|| {
                CtxWatchError::type_error(format!("s2_last {name} is not a number: {}", v.dump()))
            })?,
        };
        let refire = th.num("s2_refire_s")?;
        if now - last >= refire {
            let slot_n = int_text(floordiv(now, refire)?);
            if ge("bar_ctx")? && at_boundary {
                cand(
                    "S2",
                    format!("context bar: ctx {k}k at boundary {bkey}"),
                    "clear",
                    format!("S2|{name}|{slot_n}"),
                );
            } else {
                cand(
                    "S2",
                    format!("approaching: ctx {k}k, reach a task boundary"),
                    "ask-boundary",
                    format!("S2a|{name}|{slot_n}"),
                );
            }
            s2.set(&name, Json::Float(now));
        }
    }
    if on("S3")
        && at_boundary
        && !agents
        && let Some(i) = idle
        && ge("floor_ctx")?
        && th.num("s3_min_idle_s")? <= i
        && i <= th.num("s3_max_idle_s")?
    {
        let mins = int_text(floordiv(i, 60.0)?);
        let at = int_text(last_ts.unwrap_or_default());
        cand(
            "S3",
            format!("idle {mins} min before cache expiry, ctx {k}k"),
            "clear",
            format!("S3|{name}|{at}"),
        );
    }
    if on("S4") && slot(wstate, "s4")?.get(&sid).is_none() {
        slot(wstate, "s4")?.set(&sid, Json::Float(now));
        if let Some(i) = idle
            && i > th.num("s4_idle_s")?
            && ge("floor_ctx")?
            && !il.get("task").is_some_and(Json::truthy)
        {
            let mins = int_text(floordiv(i, 60.0)?);
            cand(
                "S4",
                format!("restored idle history: idle {mins} min, ctx {k}k, no open task"),
                "clear",
                format!("S4|{name}|{sid}"),
            );
        }
    }
    if on("S5") && ge("guard_ctx")? && !consumed {
        let hour = int_text(floordiv(now, 3600.0)?);
        cand(
            "S5",
            format!("compaction guard: ctx {k}k"),
            if agents { "report" } else { "clear" },
            format!("S5|{name}|{hour}"),
        );
    }
    let ts = iso(now)?;
    let ps = match bnd {
        Some(b) if b != 0.0 && ctx != 0 => {
            proxy_stale(&tpath, bnd, ctx, th.num("fixed_base")?, r.warn)?
        }
        _ => None,
    };
    let row = ProxyRow {
        ts,
        session: name.clone(),
        ctx,
        boundary_at: il.get("boundary_at").cloned().unwrap_or(Json::Null),
        reported_stale,
        proxy_stale: ps,
        il_readable: il_ok,
        fired: out.iter().map(|c| c.signal).collect(),
    };
    Ok((out, Some(row)))
}

/// `evaluate(sched, now, wstate, only)`: the candidates and proxy rows over
/// every schedule entry (`only`: that session alone). A caught error prints
/// `ctx-watch: <name>: <Class>: <text>` and the rest go on.
///
/// # Errors
/// [`CtxWatchError::Fatal`]: the script stops (a schedule or entry that is
/// not the shape it indexes, a bad threshold, a broken debounce state).
pub fn evaluate(
    sched: &Json,
    now: f64,
    wstate: &mut Json,
    only: Option<&str>,
    r: &Reads<'_>,
) -> Result<(Vec<Candidate>, Vec<ProxyRow>), CtxWatchError> {
    if !matches!(sched, Json::Obj(_)) {
        return Err(CtxWatchError::Fatal {
            class: "AttributeError",
            text: "the schedule is not a JSON object".into(),
        });
    }
    let entries: &[Json] = match sched.get("sessions") {
        Some(Json::Arr(a)) => a,
        Some(v) if v.truthy() => {
            return Err(CtxWatchError::type_error(format!(
                "sessions is not a list: {}",
                v.dump()
            )));
        }
        _ => &[],
    };
    let (mut cands, mut rows) = (Vec::new(), Vec::new());
    for entry in entries {
        if !matches!(entry, Json::Obj(_)) {
            return Err(CtxWatchError::Fatal {
                class: "AttributeError",
                text: format!("a schedule entry is not an object: {}", entry.dump()),
            });
        }
        if let Some(o) = only.filter(|o| !o.is_empty())
            && entry.get("name").and_then(Json::as_str) != Some(o)
        {
            continue;
        }
        match evaluate_session(entry, sched, now, wstate, r) {
            Ok((c, row)) => {
                cands.extend(c);
                rows.extend(row);
            }
            Err(e @ CtxWatchError::Caught { .. }) => {
                (r.warn)(&format!("ctx-watch: {}: {e}", py_str(entry.get("name"))));
            }
            Err(fatal) => return Err(fatal),
        }
    }
    Ok((cands, rows))
}
