//! `factory_tasks.py`'s cue side: `send_text`, `auto_send` and
//! `overdue_alert_parts`.
//!
//! Why: a due factory task whose session is idle gets its standing prompt
//! typed by the poller, at most [`MAX_SENDS`] times per due time and once
//! per [`CYCLE_S`]; overdue tasks raise one batched alert.
//! What: [`send_text`] writes the numbered actions to
//! `<shadow>/factory-actions/<session>.md` and returns the cue that names
//! it; [`auto_send`] walks the factory items with the send state
//! `<shadow>/factory-send.json` and the send log `<shadow>/factory-sends.jsonl`
//! (#12293: trial store only); [`overdue_alert_parts`] is the alert's
//! fingerprint and text. Idleness and the relay are the [`CuePorts`] the
//! caller supplies; no relay is wired before the poller flip.
//! #12301 wire-3c: [`actions_path`], [`cue_text`] and [`item_actions`] are
//! split out so the compute-only tap ([`super::overdue`]) builds the same
//! cue without writing.
//! Departures (fail closed, #12293): an unreadable or corrupt send state,
//! an actions file that cannot be written (no cue is sent naming a missing
//! file), a session name that is not a plain file name, a failed state
//! save or log append, and a factory item without `session` are errors;
//! the script reset the state, sent anyway, or skipped the write. An error
//! met after a send still saves that send first.
//! Test: `factory_auto_send_matches_python`, `factory_auto_send_corrupt_state_fails_closed`,
//! `factory_send_text_fails_closed_on_an_unwritable_actions_dir`,
//! `factory_auto_send_saves_a_counted_send_when_a_later_item_errors`,
//! `factory_send_text_refuses_a_session_name_that_leaves_the_actions_dir`.
// #12293: W3d2 tasks part 2.

use std::path::{Path, PathBuf};

use super::drive_io::{append_lines, atomic_write, dumps, gm_iso, num, read_state};
use super::factory::{COMMON_ACTIONS, FactoryRig, epoch, is_factory, session_active};
use super::shadow::ShadowRoot;
use super::steer::Item;
use crate::il::json::{Json, obj};
use crate::sha1::sha1_hex;

/// One factory cycle (seconds).
pub const CYCLE_S: f64 = super::factory::CYCLE_S;
/// Sends per due time.
pub const MAX_SENDS: i64 = 2;

/// What [`auto_send`] asks the poller.
pub trait CuePorts {
    /// `idle(session)`: the session's pane is idle with an empty box.
    fn idle(&mut self, session: &str) -> bool;
    /// `send(session, text)`: `(ok, message)` of the relay.
    fn send(&mut self, session: &str, text: &str) -> (bool, String);
}

/// Why: the cue stays short (a long paste collapses into a placeholder the
/// relay cannot see), so the numbered actions live in a file it names.
/// What: `send_text(session, actions, now, inbox)` with the inbox replaced
/// by the trial store; the cue is stamped `[<owner> Architect HH:MMZ]`.
/// Test: `factory_auto_send_matches_python`,
/// `factory_send_text_fails_closed_on_an_unwritable_actions_dir`,
/// `factory_send_text_refuses_a_session_name_that_leaves_the_actions_dir`.
///
/// # Errors
/// The session name is empty or holds `/`, `\` or `..` (it names the
/// file), or the actions file cannot be written (the script printed and
/// sent anyway).
pub fn send_text(
    session: &str,
    actions: &[String],
    now: f64,
    shadow: &ShadowRoot,
    rig: &FactoryRig,
) -> Result<String, String> {
    let path = actions_path(&shadow.factory_actions(), session)?;
    let body: String = actions
        .iter()
        .enumerate()
        .map(|(i, a)| format!("{}. {a}\n", i + 1))
        .collect();
    atomic_write(
        &path,
        &format!("# Standing factory actions for {session}\n\n{body}"),
    )
    .map_err(|e| format!("factory_tasks: cannot write {e}"))?;
    Ok(cue_text(&path, actions.len(), now, rig))
}

/// `<dir>/<session>.md`, the actions file the cue names.
///
/// # Errors
/// The session name is empty or holds `/`, `\`, NUL or `..`.
// #12301 wire-3c: split out of `send_text` for the compute-only tap (`overdue`).
pub fn actions_path(dir: &Path, session: &str) -> Result<PathBuf, String> {
    // #12293: the name becomes a file name; a separator, `..` or an absolute
    // path would write outside `<shadow>/factory-actions/`.
    if session.is_empty() || session.contains(['/', '\\', '\0']) || session.contains("..") {
        return Err(format!(
            "factory_tasks: session {session:?} is not a plain file name"
        ));
    }
    Ok(dir.join(format!("{session}.md")))
}

/// The cue naming the `n` actions in `path`, stamped `[<owner> Architect HH:MMZ]`.
// #12301 wire-3c: split out of `send_text`; the text is unchanged.
pub fn cue_text(path: &Path, n: usize, now: f64, rig: &FactoryRig) -> String {
    let stamp = chrono::DateTime::from_timestamp(now.floor() as i64, 0)
        .map(|d| d.format("%H:%MZ").to_string())
        .unwrap_or_default();
    format!(
        "[{} Architect {stamp}] Architect answer: factory run due: do your {n} standing factory actions, numbered 1-{n} in {} - Reply with one `done` line saying 'factory run' with the counts.",
        rig.owner_label,
        path.display()
    )
}

/// An item's standing actions: its truthy `actions`, else [`COMMON_ACTIONS`].
// #12301 wire-3c: split out of `auto_send` for the compute-only tap (`overdue`).
pub fn item_actions(f: &Json) -> Vec<String> {
    match f.get("actions") {
        Some(a) if a.truthy() => a
            .as_arr()
            .unwrap_or_default()
            .iter()
            .map(Json::py_str)
            .collect(),
        _ => COMMON_ACTIONS.map(str::to_owned).to_vec(),
    }
}

/// The state record of one session: reused when its `due` is this due time.
fn record_of(state: &Json, name: &str, due: &Json) -> Result<Json, String> {
    match state.get(name) {
        Some(rec @ Json::Obj(_)) if rec.get("due").unwrap_or(&Json::Null) == due => {
            for k in ["sends", "last"] {
                // #12293: a non-number would raise in the script; never reset it.
                if rec.get(k).and_then(num).is_none() {
                    return Err(format!("factory-send.json: {name}.{k} is not a number"));
                }
            }
            Ok(rec.clone())
        }
        _ => Ok(obj([
            ("due", due.clone()),
            ("sends", Json::Int(0)),
            ("last", Json::Int(0)),
        ])),
    }
}

/// Why: the poller types a due factory run into an idle session, with a
/// per-due-time cap that binds failed sends too.
/// What: `auto_send(now, idle, send, band=band)`; outcomes per session:
/// `sent`, `failed`, `busy`, `wait`, `hold` (band not `open`), `maxed`,
/// `maxed_alert` (the first cycle at the cap). With `write`, each send is
/// logged and the state saved, under the trial store only. An error inside
/// the item loop stops the pass, but the sends made before it are still
/// saved and logged, so the cap and the cycle bind on the next pass.
/// Test: `factory_auto_send_matches_python`, `factory_auto_send_corrupt_state_fails_closed`,
/// `factory_auto_send_saves_a_counted_send_when_a_later_item_errors`.
///
/// # Errors
/// An unreadable or non-object state (before any send); an item without
/// `session`, a non-number `sends`/`last`, or [`send_text`] (after the
/// pass's earlier sends are saved); or a failed save or append.
#[allow(clippy::too_many_arguments)] // the script's own parameter list
pub fn auto_send(
    now: f64,
    items: &[Item],
    sessions: &[Item],
    ports: &mut dyn CuePorts,
    shadow: &ShadowRoot,
    rig: &FactoryRig,
    write: bool,
    band: Option<&str>,
) -> Result<Vec<(String, String)>, String> {
    let state_path = shadow.factory_send_state();
    let mut state = match read_state(&state_path)? {
        Some(s @ Json::Obj(_)) => s,
        Some(_) => return Err(format!("{}: not an object", state_path.display())),
        None => Json::Obj(Vec::new()),
    };
    let (mut out, mut log) = (Vec::new(), Vec::new());
    let mut failure = None;
    for doc in items.iter().filter(|d| is_factory(&d.data)) {
        let f = doc.data.get("factory").unwrap_or(&Json::Null);
        // #12293: every in-loop error breaks to the save below, never `?`,
        // so a send made earlier in the pass is not lost.
        let Some(name) = f.get("session").map(Json::py_str) else {
            failure = Some(format!("KeyError: {} factory has no \"session\"", doc.id));
            break;
        };
        let due = epoch(f.get("next_due"));
        let ran = f.get("last_run_at").is_some_and(Json::truthy);
        if !session_active(sessions, &name) || (ran && due.is_none_or(|d| now < d)) {
            continue;
        }
        let mut rec = match record_of(&state, &name, f.get("next_due").unwrap_or(&Json::Null)) {
            Ok(r) => r,
            Err(e) => {
                failure = Some(e);
                break;
            }
        };
        let sends = rec.get("sends").and_then(num).unwrap_or(0.0);
        let last = rec.get("last").and_then(num).unwrap_or(0.0);
        let outcome = if sends >= MAX_SENDS as f64 {
            let first = !rec.get("alerted").is_some_and(Json::truthy);
            rec.set("alerted", Json::Bool(true));
            if first { "maxed_alert" } else { "maxed" }
        } else if now - last < CYCLE_S {
            "wait"
        } else if band != Some("open") {
            "hold"
        } else if !ports.idle(&name) {
            "busy"
        } else {
            let actions = item_actions(f);
            let text = match send_text(&name, &actions, now, shadow, rig) {
                Ok(t) => t,
                Err(e) => {
                    failure = Some(e);
                    break;
                }
            };
            let (ok, msg) = ports.send(&name, &text);
            rec.set("sends", Json::Int(sends as i64 + 1));
            rec.set("last", Json::Float(now));
            log.push(dumps(&obj([
                ("ts", gm_iso(now).into()),
                ("session", name.as_str().into()),
                ("item", doc.id.as_str().into()),
                ("ok", Json::Bool(ok)),
                ("result", msg.chars().take(200).collect::<String>().into()),
                ("text", text.chars().take(400).collect::<String>().into()),
            ])));
            if ok { "sent" } else { "failed" }
        };
        out.push((name.clone(), outcome.to_owned()));
        state.set(&name, rec);
    }
    if write {
        // #12293: the counted sends are saved before any in-loop error
        // surfaces, so a failure never lets the cap or the cycle reset.
        atomic_write(&state_path, &dumps(&state))?;
        if !log.is_empty() {
            append_lines(&shadow.factory_send_log(), &log)?;
        }
    }
    match failure {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

/// `overdue_alert_parts(rows)`: `(fingerprint, detail)`, or `None` when
/// nothing is overdue.
pub fn overdue_alert_parts(rows: &[(String, String, String)]) -> Option<(String, String)> {
    if rows.is_empty() {
        return None;
    }
    let key: Vec<String> = rows.iter().map(|(i, _, n)| format!("{i}@{n}")).collect();
    let fp = sha1_hex(key.join("|").as_bytes())[..12].to_owned();
    let list: Vec<String> = rows
        .iter()
        .map(|(i, s, n)| format!("{s} ({i}, due {n})"))
        .collect();
    let plural = if rows.len() == 1 { "" } else { "s" };
    Some((
        fp,
        format!(
            "{} factory task{plural} overdue: {}",
            rows.len(),
            list.join(", ")
        ),
    ))
}
