//! What the resume cost, and whether the crons came through (#12289).
//!
//! Why: the cycle's rows calibrate the clear: the context of the first turn
//! after the resume is the true floor, and the growth until the first real
//! work call is the resume's overhead. A cron the harness did not carry
//! across the clear is an alert.
//! What: [`assistant_turns`] folds a transcript into one `(epoch, ctx,
//! does_work)` per assistant message id; [`resume_cost`],
//! [`crons_carried`] and [`last_cycle_cost`] are the script's functions of
//! the same names. `does_work` is the script's heuristic: an `Agent`,
//! `Task`, `SendMessage` or edit tool call, or a Bash `gh`, `cargo`, `git
//! commit|push`, `relay.sh` or `dashboard-db` command.
//! Test: `work_bash_matches_the_regex`, `tests/ctxcycle_parity.rs`
//! (`resume-cost-and-work`, `carry-*`).

use std::path::Path;

use serde_json::Value;

use super::{Cx, Fail};
use crate::ctxwatch::{ctx_of, parse_iso, parse_iso_value, transcript_for};
use crate::il::json::Json;
use crate::pystr::{is_space, is_word};

const WORK_TOOLS: [&str; 7] = [
    "Agent",
    "Task",
    "SendMessage",
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
];

/// `WORK_BASH.search(cmd)`: `(^|[\s;&|(])(gh|cargo)\s|git\s+(commit|push)\b|relay\.sh|dashboard-db(\.py)?\s`.
pub(crate) fn work_bash(cmd: &str) -> bool {
    let c: Vec<char> = cmd.chars().collect();
    let at = |i: usize, w: &str| -> Option<usize> {
        let w: Vec<char> = w.chars().collect();
        (c.get(i..i + w.len())? == w.as_slice()).then_some(i + w.len())
    };
    let space_at = |i: usize| c.get(i).is_some_and(|ch| is_space(*ch));
    (0..=c.len()).any(|i| {
        let lead = i == 0
            || c.get(i - 1)
                .is_some_and(|p| is_space(*p) || ";&|(".contains(*p));
        let tool = lead
            && ["gh", "cargo"]
                .iter()
                .any(|w| at(i, w).is_some_and(space_at));
        let git = at(i, "git").is_some_and(|mut j| {
            let start = j;
            while space_at(j) {
                j += 1;
            }
            j > start
                && ["commit", "push"]
                    .iter()
                    .any(|w| at(j, w).is_some_and(|e| !c.get(e).is_some_and(|ch| is_word(*ch))))
        });
        let db = at(i, "dashboard-db")
            .is_some_and(|j| space_at(j) || at(j, ".py").is_some_and(space_at));
        tool || git || db || at(i, "relay.sh").is_some()
    })
}

/// `transcript_objects(path)`: every JSON object line, in file order.
/// #12289: an unreadable file or a line that is not JSON warns once per
/// read (the script skips silently).
fn transcript_objects(cx: &Cx<'_>, path: &Path) -> Vec<serde_json::Map<String, Value>> {
    let text = match std::fs::read(path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            cx.warn(&format!(
                "transcript {} is unreadable ({e}); read as empty",
                path.display()
            ));
            return Vec::new();
        }
    };
    let mut out = Vec::new();
    let mut bad = 0;
    for line in text.split_inclusive('\n') {
        match serde_json::from_str::<Value>(line) {
            Ok(Value::Object(o)) => out.push(o),
            Ok(_) => {}
            Err(_) => bad += 1,
        }
    }
    if bad > 0 {
        cx.warn(&format!(
            "transcript {} has {bad} line(s) that are not JSON; skipped",
            path.display()
        ));
    }
    out
}

/// One assistant message: when, its context, whether it did real work.
pub(crate) type Turn = (f64, i64, bool);

/// `assistant_turns(path)`: one [`Turn`] per assistant message id (the
/// blocks of one id fold into one turn: the larger ctx, work if any did).
pub(crate) fn assistant_turns(cx: &Cx<'_>, path: &Path) -> Vec<Turn> {
    let mut turns: Vec<Turn> = Vec::new();
    let mut by_id: Vec<(String, usize)> = Vec::new();
    for o in transcript_objects(cx, path) {
        if o.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let empty = serde_json::Map::new();
        let m = o
            .get("message")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let ts = match o.get("timestamp") {
            Some(Value::String(s)) => parse_iso(s),
            _ => None,
        };
        let (Some(Value::Object(u)), Some(ts)) = (m.get("usage"), ts) else {
            continue;
        };
        let Some(ctx) = ctx_of(u).filter(|c| *c > 0) else {
            continue;
        };
        let work = m
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().filter_map(Value::as_object).any(|c| {
                    if c.get("type").and_then(Value::as_str) != Some("tool_use") {
                        return false;
                    }
                    let name = c.get("name").and_then(Value::as_str).unwrap_or_default();
                    let cmd = c
                        .get("input")
                        .and_then(|i| i.get("command"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    WORK_TOOLS.contains(&name) || (name == "Bash" && work_bash(cmd))
                })
            });
        let key = m
            .get("id")
            .filter(|v| crate::self_ctx::truthy(v))
            .or_else(|| o.get("uuid"))
            .filter(|v| !v.is_null())
            .map(Value::to_string);
        match key
            .as_ref()
            .and_then(|k| by_id.iter().find(|(id, _)| id == k))
        {
            Some((_, i)) => {
                let t = &mut turns[*i];
                *t = (t.0, t.1.max(ctx), t.2 || work);
            }
            None => {
                if let Some(k) = key {
                    by_id.push((k, turns.len()));
                }
                turns.push((ts, ctx, work));
            }
        }
    }
    turns
}

/// `resume_cost(path, since)`: the first turn's context at or after
/// `since - 2`, and the growth until the first work call (`null` until one).
pub(crate) fn resume_cost(cx: &Cx<'_>, path: Option<&Path>, since: f64) -> Vec<(String, Json)> {
    let turns: Vec<Turn> = path
        .map(|p| assistant_turns(cx, p))
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.0 >= since - 2.0)
        .collect();
    let row = |first: Json, work: Json, growth: Json, n: Json| {
        vec![
            ("ctx_first_turn".to_owned(), first),
            ("ctx_first_work".to_owned(), work),
            ("ctx_growth_to_work".to_owned(), growth),
            ("turns_to_work".to_owned(), n),
        ]
    };
    let Some(first) = turns.first().map(|t| t.1) else {
        return row(Json::Null, Json::Null, Json::Null, Json::Null);
    };
    match turns.iter().enumerate().find(|(_, t)| t.2) {
        Some((n, t)) => row(
            Json::Int(first),
            Json::Int(t.1),
            Json::Int(t.1 - first),
            Json::Int(n as i64 + 1),
        ),
        None => row(Json::Int(first), Json::Null, Json::Null, Json::Null),
    }
}

/// The `id`s of a list of cron objects (`c.get("id")` of each dict, truthy only).
fn ids(items: Option<&Json>) -> Vec<Json> {
    items
        .and_then(Json::as_arr)
        .unwrap_or_default()
        .iter()
        .filter_map(|c| c.get("id").filter(|v| v.truthy()).cloned())
        .collect()
}

/// `crons_carried(path, il_crons)`: `carried`, `missing:<ids>`,
/// `no-carry-record` or `none-expected`, against the harness's
/// `session_cron_carry` record in the new transcript.
pub(crate) fn crons_carried(cx: &Cx<'_>, path: Option<&Path>, il_crons: Option<&Json>) -> String {
    let expected = ids(il_crons);
    let mut seen: Option<Vec<Value>> = None;
    for o in path.map(|p| transcript_objects(cx, p)).unwrap_or_default() {
        let Some(att) = o.get("attachment").and_then(Value::as_object) else {
            continue;
        };
        if att.get("type").and_then(Value::as_str) == Some("session_cron_carry") {
            let all = ["tasks", "otherArmed"].iter().flat_map(|k| {
                att.get(*k)
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default()
            });
            seen = Some(
                all.filter_map(|c| {
                    c.as_object()
                        .map(|m| m.get("id").cloned().unwrap_or(Value::Null))
                })
                .collect(),
            );
            break;
        }
    }
    let Some(seen) = seen else {
        return if expected.is_empty() {
            "none-expected"
        } else {
            "no-carry-record"
        }
        .to_owned();
    };
    let mut gone: Vec<String> = expected
        .iter()
        .filter(|x| {
            !seen
                .iter()
                .any(|s| Json::parse(&s.to_string()).ok().as_ref() == Some(*x))
        })
        .map(|x| crate::ctxwatch::py_str(Some(x)))
        .collect();
    gone.sort();
    gone.dedup();
    if gone.is_empty() {
        "carried".to_owned()
    } else {
        format!("missing:{}", gone.join(","))
    }
}

/// `last_cycle_cost(session)`: [`resume_cost`] of the newest live `done`
/// cycle of `session` from its logged `sid_after` and `resume_at`.
pub(crate) fn last_cycle_cost(cx: &Cx<'_>, session: &str) -> Result<Json, Fail> {
    let rows = cx.read_jsonl(&cx.p.jsonl);
    let truthy = |r: &Json, k: &str| r.get(k).is_some_and(Json::truthy);
    let Some(r) = rows.iter().rev().find(|r| {
        r.get("session").and_then(Json::as_str) == Some(session)
            && truthy(r, "live")
            && r.get("step").and_then(Json::as_str) == Some("done")
            && truthy(r, "sid_after")
            && truthy(r, "resume_at")
    }) else {
        return Ok(Json::Obj(vec![(
            "error".into(),
            Json::Str(format!(
                "no live done cycle with sid_after logged for {session}"
            )),
        )]));
    };
    let sid = super::steps::sid_text(r.get("sid_after"))?;
    let path = transcript_for(&sid, &cx.p.transcripts)?;
    let since = parse_iso_value(r.get("resume_at")).unwrap_or(0.0);
    let mut out = resume_cost(cx, path.as_deref(), since);
    let ts = r
        .get("ts")
        .cloned()
        .ok_or_else(|| Fail::Fatal("KeyError: 'ts'".into()))?;
    out.push(("session".into(), Json::Str(session.to_owned())));
    out.push(("cycle_ts".into(), ts));
    out.push((
        "ctx_after_logged".into(),
        r.get("ctx_after").cloned().unwrap_or(Json::Null),
    ));
    Ok(Json::Obj(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_bash_matches_the_regex() {
        for (cmd, want) in [
            ("gh pr view 1", true),
            ("cargo test -p x", true),
            ("git commit -m x", true),
            ("git  push", true),
            ("git pushx", false),
            ("ls -la", false),
            ("python3 datg.py digest", false),
            ("cd x && gh api", true),
            ("(cargo build)", true),
            ("xcargo build", false),
            ("x;cargo t", true),
            ("ghost run", false),
            ("./relay.sh hi", true),
            ("dashboard-db.py add", true),
            ("dashboard-db add", true),
            ("dashboard-db.pyc", false),
        ] {
            assert_eq!(work_bash(cmd), want, "{cmd}");
        }
    }
}
