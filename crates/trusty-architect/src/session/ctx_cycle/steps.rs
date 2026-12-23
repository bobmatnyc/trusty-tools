//! The steps of one `ctx-cycle.py` cycle after the gates (#12289).
//!
//! Why: each step must prove its effect before the next one runs: the
//! checkpoint is re-read, the reset and the resume are observed.
//! What: [`datg`], [`check_snapshot`], [`write_checkpoint`],
//! [`resume_line`], [`verify_clear`] (30 s, every 2 s) and
//! [`verify_resume`] (120 s, every 5 s), with the script's messages and
//! exit codes.
//! Test: `tests/ctxcycle_parity.rs` (`bad-digest`, `pilot-snapshots`,
//! `clear-not-verified`, `resume-unverified`, `live-happy`),
//! `the_checkpoint_digest_does_not_verify_the_resume`.

use std::path::{Path, PathBuf};

use super::{Cx, Fail, cycle_err, os_fatal};
use crate::ctxwatch::{Turn, entry_dir, iso, last_turn, read_il, registry_entry, transcript_for};
use crate::il::json::Json;

/// `SNAPSHOT_MAX_AGE`: a pause snapshot older than this is refused.
const SNAPSHOT_MAX_AGE: f64 = 3600.0;
const CLEAR_WAIT: u64 = 30;
const CLEAR_POLL: u64 = 2;
const RESUME_WAIT: u64 = 120;
const RESUME_POLL: u64 = 5;

/// `datg(entry, *args)` against the entry's own state dir.
pub(crate) fn datg(
    cx: &Cx<'_>,
    entry: &Json,
    project: &str,
    args: &[&str],
) -> Result<(i32, String), Fail> {
    let dir = entry_dir(entry)?;
    Ok(cx.d.datg.datg(project, args, &dir))
}

/// `check_snapshot(path, session)`: a non-empty pause snapshot under 60
/// minutes old that names the session, else `CycleError(.., 6)`.
pub(crate) fn check_snapshot(cx: &Cx<'_>, path: &str, session: &str) -> Result<(), Fail> {
    let read = std::fs::metadata(path).and_then(|m| Ok((m, std::fs::read(path)?)));
    let (meta, body) = read.map_err(|e| {
        cycle_err(
            format!(
                "pause snapshot unreadable: {}",
                crate::writers::errno_text(&e, path)
            ),
            6,
        )
    })?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64());
    let body = String::from_utf8_lossy(&body);
    if meta.len() == 0 || cx.now() - mtime > SNAPSHOT_MAX_AGE || !body.contains(session) {
        return Err(cycle_err(
            "pause snapshot empty, older than 60 min, or not naming the session",
            6,
        ));
    }
    Ok(())
}

/// A string field the script uses with `in` (`il.get(k) or ""`).
fn text_field(il: &Json, key: &str) -> Result<String, Fail> {
    match il.get(key) {
        Some(Json::Str(s)) => Ok(s.clone()),
        Some(v) if v.truthy() => Err(Fail::Fatal(format!(
            "TypeError: 'in <string>' requires string as left operand, not {}",
            if matches!(v, Json::Arr(_)) {
                "list"
            } else {
                "a non-string"
            }
        ))),
        _ => Ok(String::new()),
    }
}

/// `write_checkpoint(entry, il)`: the `datg digest` text, checked against
/// the IL, written to `<ckpt>/<name>-<iso without colons>.md` and re-read.
pub(crate) fn write_checkpoint(cx: &Cx<'_>, entry: &Json, il: &Json) -> Result<PathBuf, Fail> {
    let (name, project) = (entry.s("name"), entry.s("project"));
    let (rc, digest) = datg(cx, entry, project, &["digest"])?;
    if rc != 0 || crate::pystr::strip(&digest).is_empty() {
        return Err(cycle_err(format!("digest failed (rc={rc})"), 6));
    }
    let written = text_field(il, "written_at")?;
    let task: String = text_field(il, "task")?.chars().take(60).collect();
    if (!written.is_empty() && !digest.contains(&written))
        || (!task.is_empty() && !digest.contains(&task))
    {
        return Err(cycle_err(
            "digest does not match the IL (written_at/task missing)",
            6,
        ));
    }
    let dir = &cx.p.ckpt;
    std::fs::create_dir_all(dir).map_err(|e| os_fatal(&e, dir))?;
    let path = dir.join(format!("{name}-{}.md", iso(cx.now())?.replace(':', "")));
    std::fs::write(&path, &digest).map_err(|e| os_fatal(&e, &path))?;
    let back = std::fs::read(&path).map_err(|e| os_fatal(&e, &path))?;
    if back.is_empty() || back != digest.as_bytes() {
        return Err(cycle_err("checkpoint file did not verify after write", 6));
    }
    if datg(cx, entry, project, &["fresh"])?.0 != 0 {
        return Err(cycle_err("IL went stale while writing the checkpoint", 6));
    }
    Ok(path)
}

/// `resume_line(owner, project)`: the line typed after the clear.
pub(crate) fn resume_line(cx: &Cx<'_>, owner: &str, datg_py: &Path, project: &str) -> String {
    let secs = cx.now().floor() as i64;
    let hhmm = chrono::DateTime::from_timestamp(secs, 0)
        .map_or_else(String::new, |t| t.format("%H:%MZ").to_string());
    format!(
        "[{owner} Architect {hhmm}] Context cleared by the IL cycle. Resume: run python3 {} --project {project} digest. \
         Crons and Monitors survive the clear and keep firing: re-create none (CronList will not show them; the \
         digest keeps their ids). Verify each owed check by command, then continue \"next\". Do not run \
         /tm-session-resume.",
        datg_py.display()
    )
}

/// `x or ""` of a registry `sessionId`, as the script hands it to `transcript_for`.
pub(crate) fn sid_text(sid: Option<&Json>) -> Result<String, Fail> {
    match sid {
        Some(Json::Str(s)) => Ok(s.clone()),
        Some(v) if v.truthy() => Err(Fail::Fatal(
            "TypeError: the registry sessionId is not a string".into(),
        )),
        _ => Ok(String::new()),
    }
}

/// `last_turn(transcript_for(sid))`, `None` when there is no transcript.
pub(crate) fn turn_of(cx: &Cx<'_>, sid: &str) -> Result<(Option<PathBuf>, Option<Turn>), Fail> {
    let path = transcript_for(sid, &cx.p.transcripts)?;
    let turn = match &path {
        Some(p) => last_turn(p, &cx.sink())?,
        None => None,
    };
    Ok((path, turn))
}

/// `registry_entry(session)`.
pub(crate) fn registry(cx: &Cx<'_>, session: &str) -> Option<Json> {
    registry_entry(session, &cx.p.sessions_dir, cx.d.alive, &cx.sink())
}

/// `verify_clear(session, sid_before, ctx_before)`: how the reset was seen.
pub(crate) fn verify_clear(
    cx: &Cx<'_>,
    session: &str,
    sid_before: Option<&Json>,
    ctx_before: Option<i64>,
) -> Result<&'static str, Fail> {
    let mut waited = 0;
    while waited <= CLEAR_WAIT {
        let reg = registry(cx, session);
        let sid = reg.as_ref().and_then(|r| r.get("sessionId"));
        if sid.is_some_and(Json::truthy) && sid != sid_before {
            return Ok("session id changed");
        }
        if reg.as_ref().is_some_and(Json::truthy)
            && let Some(before) = ctx_before.filter(|c| *c != 0)
        {
            let (_, turn) = turn_of(cx, &sid_text(sid)?)?;
            if turn.is_some_and(|t| (t.ctx as f64) < before as f64 * 0.5) {
                return Ok("ctx dropped over 50%");
            }
        }
        if super::pane::fresh_screen(cx, session)? {
            return Ok("fresh welcome screen");
        }
        cx.sleep(CLEAR_POLL);
        waited += CLEAR_POLL;
    }
    Err(cycle_err(
        "reset not verified within 30 s: resume line not sent",
        5,
    ))
}

/// The digest records of the entry's `log.jsonl` at or after `since_iso`
/// (the script's `log_has_digest` test, counted).
pub(crate) fn digests_since(cx: &Cx<'_>, entry: &Json, since_iso: &str) -> Result<usize, Fail> {
    let log = entry_dir(entry)?.join("log.jsonl");
    let first_truthy = |r: &Json, a: &str, b: &str| -> Option<Json> {
        [a, b]
            .iter()
            .find_map(|k| r.get(k).filter(|v| v.truthy()).cloned())
    };
    Ok(cx
        .read_jsonl(&log)
        .iter()
        .filter(|r| {
            first_truthy(r, "ev", "kind") == Some(Json::Str("digest".into()))
                && first_truthy(r, "t", "ts")
                    .map_or_else(String::new, |v| crate::ctxwatch::py_str(Some(&v)))
                    .as_str()
                    >= since_iso
        })
        .count())
}

/// What a verified resume read: the context, the transcript and the session id.
pub(crate) type Resumed = (Option<i64>, Option<PathBuf>, Option<Json>);

/// `verify_resume(entry, written_before, cleared_at)`: a new turn after the
/// clear with an IL write or a digest read.
// #12289: departure: `digests_before` holds the digest records already
// logged at the clear (the checkpoint's own `datg digest` logs one at minute
// resolution, which the script's `>= since` string compare counts); only a
// newer record verifies the resume.
pub(crate) fn verify_resume(
    cx: &Cx<'_>,
    entry: &Json,
    written_before: Option<&Json>,
    cleared_at: f64,
    digests_before: usize,
) -> Result<Resumed, Fail> {
    let since = iso(cleared_at)?;
    let mut waited = 0;
    while waited <= RESUME_WAIT {
        let reg = registry(cx, entry.s("name"));
        let sid = reg.as_ref().and_then(|r| r.get("sessionId")).cloned();
        let (path, turn) = turn_of(cx, &sid_text(sid.as_ref())?)?;
        let (il, _) = read_il(entry, &cx.sink())?;
        if let Some(t) = turn
            && t.ts.is_some_and(|ts| ts != 0.0 && ts > cleared_at)
            && (il.get("written_at") != written_before
                || digests_since(cx, entry, &since)? > digests_before)
        {
            return Ok((Some(t.ctx), path, sid));
        }
        cx.sleep(RESUME_POLL);
        waited += RESUME_POLL;
    }
    Err(cycle_err(
        "resume_unverified: no new turn with a digest read or IL write in 120 s",
        7,
    ))
}
