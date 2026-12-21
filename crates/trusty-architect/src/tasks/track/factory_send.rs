//! `factory_tasks.py`'s cue side: `send_text`, `auto_send` and
//! `overdue_alert_parts`.
//!
//! Why: a due factory task whose session is idle gets its standing prompt
//! typed by the poller, at most [`MAX_SENDS`] times per due time and once
//! per [`CYCLE_S`]; overdue tasks raise one batched alert.
//! What: [`send_text`] writes the numbered actions to
//! `<actions dir>/<session>.md` and returns the cue that names it;
//! [`auto_send`] walks the factory items with the send state and the send log
//! of a [`SendPaths`]: the trial store's, or the live inbox's for the live
//! poller step (#12301); [`overdue_alert_parts`] is the alert's fingerprint
//! and text. Idleness, the pre-send checks and the relay are the [`CuePorts`]
//! the caller supplies.
//! #12301 wire-3f, write-ahead: the record is saved with `status: sending`
//! before the relay runs, and `sent`, `refused` or `unknown` after it.
//! `refused` is an answer that proves nothing was typed; like `sent` it may be
//! followed by a second send after [`CYCLE_S`]. `unknown` is every other
//! answer, and every record a later pass still finds at `sending`; such a cue
//! is not sent again for that due time and has the outcome `unknown_alert`
//! once. The Python reader uses `due`, `sends`, `last` and `alerted` and keeps
//! the other keys, so a `sending` or `unknown` record carries `sends`
//! [`MAX_SENDS`] and `alerted`: used up for Python too, after a rollback or a
//! kill. `unknown_alerted` is the port's own flag for its one alert.
//! Departures (fail closed, #12293): an unreadable or corrupt send state,
//! an actions file that cannot be written (no cue is sent naming a missing
//! file), a session name that is not a plain file name, `actions` that is not
//! a list, a failed state save or log append, and a factory item without
//! `session` are errors; the script reset the state, sent anyway, or skipped
//! the write.
//! Test: `factory_auto_send_matches_python`, `factory_auto_send_corrupt_state_fails_closed`,
//! `factory_send_text_fails_closed_on_an_unwritable_actions_dir`,
//! `factory_auto_send_saves_a_counted_send_when_a_later_item_errors`,
//! `factory_send_text_refuses_a_session_name_that_leaves_the_actions_dir`,
//! `factory_send_saves_the_record_before_the_send`,
//! `factory_send_crash_between_record_and_send_never_double_sends`,
//! `factory_send_refused_is_tried_once_more_after_an_hour`.
// #12293: W3d2 tasks part 2.

use std::path::{Path, PathBuf};

use super::drive_io::{append_lines, atomic_write, dumps, gm_iso, num};
use super::factory::{COMMON_ACTIONS, FactoryRig, epoch, is_factory, session_active};
use super::shadow::ShadowRoot;
use super::steer::Item;
use super::unrecorded::send_state;
use crate::il::json::{Json, obj};
use crate::sha1::sha1_hex;

/// One factory cycle (seconds).
pub const CYCLE_S: f64 = super::factory::CYCLE_S;
/// Sends per due time.
pub const MAX_SENDS: i64 = 2;

/// Record `status` written before the relay runs.
pub const SENDING: &str = "sending";
/// Record `status` of a confirmed send.
pub const SENT: &str = "sent";
/// Record `status` of a send the relay refused with nothing typed.
pub const REFUSED: &str = "refused";
/// Record `status` of a send nothing confirmed.
pub const UNKNOWN: &str = "unknown";

/// What the relay's answer proves.
// #12301 ruling G: only `Refused` and `Sent` may be followed by a second send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relayed {
    /// The cue was typed and submitted.
    Sent,
    /// The relay typed nothing.
    Refused,
    /// Anything else: text may be in the box, or the cue may have gone out.
    Unknown,
}

/// What [`auto_send`] asks the poller.
pub trait CuePorts {
    /// `idle(session)`: the session's pane is idle with an empty box.
    fn idle(&mut self, session: &str) -> bool;
    /// Checks made directly before each send, before its record is saved.
    ///
    /// # Errors
    /// Why nothing may be sent now; the pass stops.
    // #12301: the live port re-reads the cutover marker here.
    fn ready(&mut self, session: &str) -> Result<(), String>;
    /// `send(session, text)`: what the relay's answer proves, and its message.
    fn send(&mut self, session: &str, text: &str) -> (Relayed, String);
    /// Relay runs one pass may start; the script has no such limit.
    // #12301 gap 4: the live port allows one.
    fn max_relays(&self) -> usize {
        usize::MAX
    }
}

/// The files one [`auto_send`] pass writes.
// #12301: the live step passes the inbox's files, the trial the shadow's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendPaths {
    /// `factory-send.json`.
    pub state: PathBuf,
    /// `factory-sends.jsonl`.
    pub log: PathBuf,
    /// `factory-actions/`.
    pub actions: PathBuf,
}

impl SendPaths {
    /// The trial store's files.
    pub fn trial(shadow: &ShadowRoot) -> Self {
        Self {
            state: shadow.factory_send_state(),
            log: shadow.factory_send_log(),
            actions: shadow.factory_actions(),
        }
    }

    /// The files the script uses in `inbox`.
    pub fn inbox(inbox: &Path) -> Self {
        Self {
            state: inbox.join("factory-send.json"),
            log: inbox.join("factory-sends.jsonl"),
            actions: inbox.join("factory-actions"),
        }
    }
}

/// What one [`auto_send`] pass did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SendPass {
    /// `(session, outcome)` in item order.
    pub outcomes: Vec<(String, String)>,
    /// What stopped the pass; the outcomes before it still hold.
    // #12301: beside the outcomes, so an error does not drop their alerts.
    pub error: Option<String>,
}

/// Why: the cue stays short (a long paste collapses into a placeholder the
/// relay cannot see), so the numbered actions live in a file it names.
/// What: `send_text(session, actions, now, inbox)` with the actions file in
/// `dir`; the cue is stamped `[<owner> Architect HH:MMZ]`.
/// Test: `factory_auto_send_matches_python`,
/// `factory_send_text_fails_closed_on_an_unwritable_actions_dir`,
/// `factory_send_text_refuses_a_session_name_that_leaves_the_actions_dir`.
///
/// # Errors
/// The session name is empty or holds `/`, `\` or `..` (it names the
/// file), [`cue_text`] fails, or the actions file cannot be written (the
/// script printed and sent anyway).
pub fn send_text(
    session: &str,
    actions: &[String],
    now: f64,
    dir: &Path,
    rig: &FactoryRig,
) -> Result<String, String> {
    let path = actions_path(dir, session)?;
    let cue = cue_text(&path, actions.len(), now, rig)?;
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
    Ok(cue)
}

/// `<dir>/<session>.md`, the actions file the cue names.
///
/// # Errors
/// The session name is empty or holds `/`, `\`, NUL or `..`.
// #12301 wire-3c: split out of `send_text` for the compute-only tap (`overdue`).
pub fn actions_path(dir: &Path, session: &str) -> Result<PathBuf, String> {
    // #12293: the name becomes a file name; a separator, `..` or an absolute
    // path would write outside `factory-actions/`.
    if session.is_empty() || session.contains(['/', '\\', '\0']) || session.contains("..") {
        return Err(format!(
            "factory_tasks: session {session:?} is not a plain file name"
        ));
    }
    Ok(dir.join(format!("{session}.md")))
}

/// The cue naming the `n` actions in `path`, stamped `[<owner> Architect HH:MMZ]`.
///
/// # Errors
/// An empty owner label, or a `now` that is no time.
// #12301: the wording of the script's current `send_text`, byte for byte.
pub fn cue_text(path: &Path, n: usize, now: f64, rig: &FactoryRig) -> Result<String, String> {
    if rig.owner_label.is_empty() {
        return Err("factory_tasks: no owner_name for the cue's marker".to_owned());
    }
    let stamp = chrono::DateTime::from_timestamp(now.floor() as i64, 0)
        .ok_or_else(|| format!("factory_tasks: {now} is not a time"))?
        .format("%H:%MZ");
    Ok(format!(
        "[{} Architect {stamp}] Architect answer: factory run due: do your {n} standing factory actions, numbered 1-{n} in {} - Send the Architect one message, kind `done`, saying 'factory run' with the counts; a line printed in your pane is not counted.",
        rig.owner_label,
        path.display()
    ))
}

/// An item's standing actions: its truthy `actions`, else [`COMMON_ACTIONS`].
///
/// # Errors
/// `actions` is truthy and not a list.
// #12301 wire-3c: split out of `auto_send` for the compute-only tap (`overdue`).
pub fn item_actions(f: &Json) -> Result<Vec<String>, String> {
    match f.get("actions") {
        Some(a) if a.truthy() => a
            .as_arr()
            .map(|l| l.iter().map(Json::py_str).collect())
            .ok_or_else(|| "factory_tasks: actions is not a list".to_owned()),
        _ => Ok(COMMON_ACTIONS.map(str::to_owned).to_vec()),
    }
}

/// One session's record, checked.
pub(super) struct Record {
    pub(super) json: Json,
    pub(super) sends: f64,
    pub(super) last: f64,
    /// A send of this due time that nothing confirmed.
    pub(super) unknown: bool,
}

/// The state record of one session: reused when its `due` is this due time.
pub(super) fn record_of(state: &Json, name: &str, due: &Json) -> Result<Record, String> {
    let rec = match state.get(name) {
        Some(rec @ Json::Obj(_)) if rec.get("due").unwrap_or(&Json::Null) == due => rec,
        _ => {
            return Ok(Record {
                json: obj([
                    ("due", due.clone()),
                    ("sends", Json::Int(0)),
                    ("last", Json::Int(0)),
                ]),
                sends: 0.0,
                last: 0.0,
                unknown: false,
            });
        }
    };
    // #12293: a non-number would raise in the script; never reset it.
    let number = |k: &str| {
        rec.get(k)
            .and_then(num)
            .ok_or_else(|| format!("factory-send.json: {name}.{k} is not a number"))
    };
    // #12301: a record still `sending` belongs to a pass that died in its send.
    let unknown = match rec.get("status") {
        None => false,
        Some(Json::Str(s)) if s == SENT || s == REFUSED => false,
        Some(Json::Str(s)) if s == SENDING || s == UNKNOWN => true,
        Some(_) => return Err(format!("factory-send.json: {name}.status is not known")),
    };
    Ok(Record {
        sends: number("sends")?,
        last: number("last")?,
        unknown,
        json: rec.clone(),
    })
}

/// Marks a record as used up for both readers: the script reads `sends` at the
/// cap with `alerted` as `maxed` and sends nothing.
// #12301 ruling H.
pub(super) fn use_up(rec: &mut Json, status: &'static str) {
    rec.set("sends", Json::Int(MAX_SENDS));
    rec.set("alerted", Json::Bool(true));
    rec.set("status", status);
}

/// One pass's working values.
struct Pass<'a> {
    now: f64,
    paths: &'a SendPaths,
    rig: &'a FactoryRig,
    state: Json,
    /// `(session, flag)` set at the end of the pass, not in a pre-send save:
    /// a pass killed in a later send raises the alert again instead of never.
    told: Vec<(String, &'static str)>,
    /// Relay runs started.
    relays: usize,
}

impl Pass<'_> {
    fn save(&self) -> Result<(), String> {
        atomic_write(&self.paths.state, &dumps(&self.state))
    }

    /// The alert outcome the first time, the quiet one after it.
    fn once(
        &mut self,
        name: &str,
        rec: &Json,
        flag: &'static str,
        outs: [&'static str; 2],
    ) -> &'static str {
        if rec.get(flag).is_some_and(Json::truthy) {
            return outs[1];
        }
        self.told.push((name.to_owned(), flag));
        outs[0]
    }

    /// One cue, write-ahead: the port's checks, the actions file, the record
    /// saved as `sending` and used up, the relay, the record saved as `sent`
    /// or `refused` with its true count or as `unknown`, the log line.
    ///
    /// # Errors
    /// Before the relay: nothing was sent and no send is counted. After it:
    /// the outcome is given too.
    fn send(
        &mut self,
        item: &str,
        name: &str,
        f: &Json,
        rec: Record,
        ports: &mut dyn CuePorts,
    ) -> Result<(&'static str, Option<String>), String> {
        // #12301: before the actions file, which is the trace of an attempt
        // (`unrecorded`); a refused check is none.
        ports.ready(name)?;
        let text = send_text(
            name,
            &item_actions(f)?,
            self.now,
            &self.paths.actions,
            self.rig,
        )?;
        let before = self.state.clone();
        let mut json = rec.json;
        json.set("last", Json::Float(self.now));
        let mut counted = json.clone();
        counted.set("sends", Json::Int(rec.sends as i64 + 1));
        use_up(&mut json, SENDING);
        self.state.set(name, json.clone());
        // #12301: no record on disk, no send.
        if let Err(e) = self.save() {
            self.state = before;
            return Err(e);
        }
        self.relays += 1;
        let (answer, msg) = ports.send(name, &text);
        let status = match answer {
            Relayed::Sent => SENT,
            Relayed::Refused => REFUSED,
            Relayed::Unknown => UNKNOWN,
        };
        if answer != Relayed::Unknown {
            json = counted;
        }
        json.set("status", status);
        self.state.set(name, json.clone());
        // #12301: a failed save leaves `sending`, which the next pass reads
        // as unknown; the cue is not sent twice.
        let saved = self.save();
        let line = dumps(&obj([
            ("ts", gm_iso(self.now).into()),
            ("session", name.into()),
            ("item", item.into()),
            ("ok", Json::Bool(answer == Relayed::Sent)),
            ("result", msg.chars().take(200).collect::<String>().into()),
            ("text", text.chars().take(400).collect::<String>().into()),
        ]));
        let logged = append_lines(&self.paths.log, &[line]);
        let outcome = match answer {
            Relayed::Unknown => {
                self.once(name, &json, "unknown_alerted", ["unknown_alert", "unknown"])
            }
            _ => status,
        };
        Ok((outcome, saved.and(logged).err()))
    }
}

/// Why: the poller types a due factory run into an idle session, with a
/// per-due-time cap, and a killed pass never types the same cue twice.
/// What: `auto_send(now, idle, send, band=band)`; outcomes per session:
/// `sent`, `refused` (nothing typed), `unknown_alert` (the pass that finds an
/// unconfirmed send),
/// `unknown` (later passes), `busy`, `wait`, `hold` (band not `open`),
/// `maxed`, `maxed_alert` (the first pass at the cap), `later` (due, but the
/// pass has started [`CuePorts::max_relays`]; no record is made, so the cue
/// stays due). Each send is
/// write-ahead (see the module docs). An error stops the pass; the earlier
/// sends are on disk and their outcomes are returned beside it.
/// Test: `factory_auto_send_matches_python`, `factory_auto_send_corrupt_state_fails_closed`,
/// `factory_auto_send_saves_a_counted_send_when_a_later_item_errors`,
/// `factory_send_saves_the_record_before_the_send`,
/// `factory_send_crash_between_record_and_send_never_double_sends`,
/// `factory_send_state_write_failure_sends_nothing`.
///
/// # Errors
/// An unreadable or non-object state (before any send). Later errors are
/// [`SendPass::error`].
pub fn auto_send(
    now: f64,
    items: &[Item],
    sessions: &[Item],
    ports: &mut dyn CuePorts,
    paths: &SendPaths,
    rig: &FactoryRig,
    band: Option<&str>,
) -> Result<SendPass, String> {
    let state = send_state(&paths.state)?;
    let mut pass = Pass {
        now,
        paths,
        rig,
        state,
        told: Vec::new(),
        relays: 0,
    };
    let mut out = SendPass::default();
    for doc in items.iter().filter(|d| is_factory(&d.data)) {
        match one(&mut pass, doc, sessions, ports, band) {
            Ok(None) => {}
            Ok(Some((name, outcome, error))) => {
                out.outcomes.push((name, outcome.to_owned()));
                out.error = error;
            }
            Err(e) => out.error = Some(e),
        }
        // #12293: an error breaks to the save below, never `?`.
        if out.error.is_some() {
            break;
        }
    }
    for (name, flag) in std::mem::take(&mut pass.told) {
        if let Some(rec) = pass.state.get_mut(&name) {
            rec.set(flag, Json::Bool(true));
        }
    }
    if let Err(e) = pass.save() {
        out.error.get_or_insert(e);
    }
    Ok(out)
}

/// One item's outcome and the error met after its send; `None` when no cue
/// is due.
type ItemOutcome = Option<(String, &'static str, Option<String>)>;

/// One item of [`auto_send`].
fn one(
    pass: &mut Pass<'_>,
    doc: &Item,
    sessions: &[Item],
    ports: &mut dyn CuePorts,
    band: Option<&str>,
) -> Result<ItemOutcome, String> {
    let f = doc.data.get("factory").unwrap_or(&Json::Null);
    let name = f
        .get("session")
        .map(Json::py_str)
        .ok_or_else(|| format!("KeyError: {} factory has no \"session\"", doc.id))?;
    let due = epoch(f.get("next_due"));
    let ran = f.get("last_run_at").is_some_and(Json::truthy);
    if !session_active(sessions, &name) || (ran && due.is_none_or(|d| pass.now < d)) {
        return Ok(None);
    }
    let mut rec = record_of(&pass.state, &name, f.get("next_due").unwrap_or(&Json::Null))?;
    let outcome = if rec.unknown {
        // #12301: text may be in the box; never send this due time again.
        use_up(&mut rec.json, UNKNOWN);
        pass.once(
            &name,
            &rec.json,
            "unknown_alerted",
            ["unknown_alert", "unknown"],
        )
    } else if rec.sends >= MAX_SENDS as f64 {
        pass.once(&name, &rec.json, "alerted", ["maxed_alert", "maxed"])
    } else if pass.now - rec.last < CYCLE_S {
        "wait"
    } else if band != Some("open") {
        "hold"
    } else if pass.relays >= ports.max_relays() {
        return Ok(Some((name, "later", None)));
    } else if !ports.idle(&name) {
        "busy"
    } else {
        let (outcome, error) = pass.send(&doc.id, &name, f, rec, ports)?;
        return Ok(Some((name, outcome, error)));
    };
    pass.state.set(&name, rec.json);
    Ok(Some((name, outcome, None)))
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
