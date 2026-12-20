//! Shadow mode: the poll cycle as a dry-run script job, and its record.
//!
//! Why: the Architect decides the cutover from evidence that the scheduler
//! would fire the same wakes as the Python poller. A dry run writes nothing,
//! so each run needs its own record that a parity join can read, and the run
//! must never touch the live inbox, take `poll.lock` or send keys (R4).
//! What: [`plan`] gives the dry run its own state file in the scratch inbox
//! (`local/meta/shadow/dry-run-state.json`), seeded from the live
//! `poll-state.json` at each daemon start ([`plan_with_seed`]) and then kept,
//! so the dry run dedupes across cycles. It
//! builds the dry-run [`RunSpec`] with `ARCHITECT_INBOX_DIR` pointing at the
//! scratch inbox, `ARCHITECT_READ_INBOX_DIR` at the live one (read-only
//! queues, MB1595) and `ARCHITECT_DRY_RUN_STATE` at that file. [`parse_decision`]
//! reads the dry-run's stdout: the cycle line (`panes= new= woken= logged=
//! suppressed= wake=`), one `would alert:` line per new alert and, from the
//! MB1595 fix round, the structured `would alert key:` and `would wake key:`
//! JSON lines after the `shadow keys: v1` marker. With the marker the keys
//! come only from the JSON (session, kind, fingerprint); older output falls
//! back to [`parse_display`], which knows the displays that do not have the
//! `[session]: kind:` shape. [`record`] appends one [`ShadowRecord`] to
//! `inbox/shadow-wakes.jsonl`; the alert detail text is dropped.
//! A timed-out run's stdout is copied aside before the next run truncates it
//! (#13397). The record carries the band row's `load15` (#11826) and the PM-inbox
//! intake read's start and end ([`PmIntake`], #13397), and the Rust ledger
//! half's step and tap lines ([`LedgerTrace`], #12301 wire-3c).
//! Test: `parse_decision_reads_the_cycle_and_alerts`,
//! `parse_decision_reads_the_pm_intake_line`,
//! `shadow_record_carries_the_band_load15`,
//! `parse_decision_prefers_structured_keys`, `parse_display_keys_the_mis_keyed_displays`,
//! `shadow_plan_seeds_a_scratch_inbox_and_never_writes_the_live_one`,
//! `shadow_plan_keeps_the_dry_runs_own_state`,
//! `shadow_record_carries_the_contract_fields`, `failed_shadow_run_is_recorded_as_failed`,
//! `timed_out_shadow_stdout_survives_the_next_run`, `ledger_trace_lines_round_trip`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::config::PollJob;
use super::engine_run::POLL_JOB;
use super::runlog::append_jsonl;
use super::slot::day_key;
use super::spawn::{RunResult, RunSpec};
use super::{Layout, SchedError};
use crate::classify::alerts::iso;
use crate::gh_limit;
use crate::poller::steps::ledger_trace::{self, LedgerTrace};
use crate::poller::{svc_probe, token};
use crate::sha256::sha256_hex;

/// What a finished shadow run needs to write its record.
#[derive(Debug, Clone)]
pub struct ShadowCtx {
    /// The file the dry-run's stdout went to.
    pub stdout: PathBuf,
    /// Seconds between cycles; the record's join window.
    pub interval_s: u64,
}

/// One alert the shadow cycle would raise.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ShadowAlert {
    /// tmux session, or empty.
    pub session: String,
    /// Alert kind.
    pub kind: String,
}

/// An alert's identity: session, kind and fingerprint (MB1595 fix round).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EventKey {
    /// tmux session, or empty.
    pub session: String,
    /// Alert kind.
    pub kind: String,
    /// The alert's fingerprint (its dedupe key with session and kind).
    pub fingerprint: String,
}

/// One alert the shadow cycle's triage woke for.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WokenKey {
    /// The alert.
    #[serde(flatten)]
    pub key: EventKey,
    /// No rule decided it (the Haiku path); parity leaves it out.
    #[serde(default)]
    pub haiku: bool,
}

/// One `inbox/shadow-wakes.jsonl` line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShadowRecord {
    /// When the cycle ran (UTC ISO).
    pub ts: String,
    /// Always `poll`.
    pub job: String,
    /// The slot, Unix seconds.
    pub slot: i64,
    /// Always `shadow`.
    pub mode: String,
    /// Seconds in this record's join window.
    pub interval_s: u64,
    /// False when the dry-run failed or printed no cycle line.
    pub ok: bool,
    /// Panes seen.
    pub panes: Option<u64>,
    /// New alerts.
    pub new: Option<u64>,
    /// Alerts that would wake the Architect.
    pub woken: Option<u64>,
    /// Alerts logged only.
    pub logged: Option<u64>,
    /// Alerts suppressed.
    pub suppressed: Option<u64>,
    /// The wake decision, as the poller prints it.
    pub wake_phrase: Option<String>,
    /// The pane a wake would go to.
    pub wake_target: Option<String>,
    /// The alerts, without detail text.
    pub alerts: Vec<ShadowAlert>,
    /// A short hash of the sorted alert keys.
    pub digest_sha: String,
    /// Why the run failed, when it did.
    pub error: Option<String>,
    /// Woken alerts no triage rule decided (the Haiku path, MB1595); parity
    /// leaves them out. Absent in records written before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub haiku_woken: Option<u64>,
    /// The alerts with fingerprints, from the structured dry-run lines;
    /// absent in records written before the MB1595 fix round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alert_keys: Option<Vec<EventKey>>,
    /// The alerts triage woke for; absent before the MB1595 fix round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub woken_keys: Option<Vec<WokenKey>>,
    /// `<load15>/<cores>` as the cycle's `band` row printed it, so parity
    /// can prove a band row (#11826); absent when the cycle raised none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub band_load15: Option<String>,
    /// When the cycle read the PM inbox and checked acks and replies
    /// (#13397); absent in records written before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pm_intake: Option<PmIntake>,
    /// The Rust ledger half's step and tap lines (#12301 wire-3c); absent
    /// in records written before them or when the cycle ran no ledger step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<LedgerTrace>,
}

/// The PM-inbox intake read of one shadow cycle, UTC ISO with milliseconds
/// (#13397).
///
/// Why: a `pm_message` ack race turns on whether the ack landed before or
/// after the shadow read the queue and the ack and reply files; the record's
/// `ts` is only the run start, in whole seconds.
/// What: `ts` is the wall clock just before `pm_intake_alerts` read
/// `pm-messages.jsonl` (the name `poll-phases.jsonl` gives its time), `end`
/// just after it returned; the ack and reply files are read between them.
/// Test: `parse_decision_reads_the_pm_intake_line`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PmIntake {
    /// The read's start.
    pub ts: String,
    /// The read's end.
    pub end: String,
}

/// The prefix of the dry run's PM-intake line: a [`PmIntake`] as JSON.
pub const PM_INTAKE_PREFIX: &str = "shadow pm intake: ";

/// The parsed dry-run output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decision {
    /// `panes=`.
    pub panes: Option<u64>,
    /// `new=`.
    pub new: Option<u64>,
    /// `woken=`.
    pub woken: Option<u64>,
    /// `logged=`.
    pub logged: Option<u64>,
    /// `suppressed=`.
    pub suppressed: Option<u64>,
    /// `wake=` up to `architect=`.
    pub wake: Option<String>,
    /// The alerts.
    pub alerts: Vec<ShadowAlert>,
    /// `triage haiku-path wakes: N`.
    pub haiku_woken: Option<u64>,
    /// `would alert key:` lines; `Some` once the keys marker is seen.
    pub keys: Option<Vec<EventKey>>,
    /// `would wake key:` lines; `Some` once the keys marker is seen.
    pub woken_keys: Option<Vec<WokenKey>>,
    /// The `band` row's `load15 <value>/<cores>` (#11826).
    pub band_load15: Option<String>,
    /// The [`PM_INTAKE_PREFIX`] line (#13397).
    pub pm_intake: Option<PmIntake>,
    /// The ledger step and tap lines (#12301 wire-3c).
    pub ledger: Option<LedgerTrace>,
}

/// `9.4/16` from a band display `band: builder band a -> b (load15 9.4/16
/// cores, ...)` (`poller/band.rs`); `None` for any other display.
fn band_load15(display: &str) -> Option<String> {
    let rest = display.strip_prefix("band: builder band ")?;
    let (_, tail) = rest.split_once("(load15 ")?;
    Some(tail.split_once(" cores")?.0.to_owned())
}

fn kv<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let at = line.find(&format!(" {key}="))? + key.len() + 2;
    let rest = &line[at..];
    Some(rest.split(' ').next().unwrap_or(rest))
}

/// Reads a dry-run's stdout; see the module doc.
pub fn parse_decision(stdout: &str) -> Decision {
    let mut d = Decision::default();
    for line in stdout.lines() {
        let t = line.trim_start();
        if t == KEYS_MARKER {
            d.keys.get_or_insert_with(Vec::new);
            d.woken_keys.get_or_insert_with(Vec::new);
        } else if let Some(j) = t.strip_prefix("would alert key: ") {
            if let Ok(k) = serde_json::from_str(j) {
                d.keys.get_or_insert_with(Vec::new).push(k);
            }
        } else if let Some(j) = t.strip_prefix(PM_INTAKE_PREFIX) {
            // #13397: an unreadable line leaves the intake unknown.
            d.pm_intake = serde_json::from_str(j).ok();
        } else if let Some(j) = t.strip_prefix("would wake key: ") {
            if let Ok(k) = serde_json::from_str(j) {
                d.woken_keys.get_or_insert_with(Vec::new).push(k);
            }
        } else if let Some(alert) = t.strip_prefix("would alert: ") {
            d.alerts.push(parse_display(alert));
            // #11826: the band decision's load15, for the parity proof.
            if let Some(load) = band_load15(alert) {
                d.band_load15 = Some(load);
            }
        } else if let Some(n) = line.trim_start().strip_prefix("triage haiku-path wakes: ") {
            d.haiku_woken = n.trim().parse().ok();
        } else if line.contains(" panes=") && line.contains(" woken=") {
            let num = |k| kv(line, k).and_then(|v| v.parse().ok());
            (d.panes, d.new, d.woken) = (num("panes"), num("new"), num("woken"));
            (d.logged, d.suppressed) = (num("logged"), num("suppressed"));
            d.wake = line
                .split_once(" wake=")
                .map(|(_, w)| w.split(" architect=").next().unwrap_or(w).trim().to_owned());
        }
    }
    // #12301 wire-3c: the per-step and tap lines of the Rust ledger half.
    d.ledger = ledger_trace::parse(stdout);
    // MB1595 fix round: structured keys win over the display text.
    if let Some(keys) = &d.keys {
        d.alerts = keys
            .iter()
            .map(|k| ShadowAlert {
                session: k.session.clone(),
                kind: k.kind.clone(),
            })
            .collect();
    }
    d
}

/// The marker the dry run prints before its structured key lines.
pub const KEYS_MARKER: &str = "shadow keys: v1";

/// Displays that do not have the `[session]: kind:` shape: (prefix, session,
/// kind), from `fleet-poll.py`'s overrides (selftest, owner, dashboard).
const DISPLAY_KINDS: [(&str, &str, &str); 16] = [
    ("[runtime selftest]: failing: ", "", "selftest_fail"),
    ("[owner] feedback on ", "", "owner_feedback"),
    ("[owner] INTERACTIVE: ", "", "owner_interactive"),
    ("[owner] status request ", "", "status_request"),
    ("[owner] nudge ", "", "nudge"),
    ("[dashboard]: user state -> ", "", "user_state"),
    ("[dashboard]: morning brief due ", "", "morning_brief"),
    ("[dashboard]: dream pass due ", "", "dream"),
    ("[dashboard]: stale tasks: ", "", "stale_tasks"),
    ("[dashboard]: factory overdue: ", "", "factory_overdue"),
    (
        "[dashboard]: status update requested: ",
        "",
        "status_request",
    ),
    ("[dashboard]: resume requested: ", "", "resume_request"),
    ("[dashboard]: steer for ", "", "steer"),
    ("[owner] ", "", "owner_answer"),
    ("[dashboard]: ", "", "steer"),
    ("[runtime selftest]: ", "", "selftest_fail"),
];

/// A display into session and kind: a known override shape from
/// [`DISPLAY_KINDS`] (an owner line ending ` won't do: ...` is
/// `owner_wont_do`), a token display `[s]: token <rule>: ...` as `token`,
/// else `[session]: kind: detail` (or `kind: detail`).
pub fn parse_display(display: &str) -> ShadowAlert {
    let key = |s: &str, k: &str| ShadowAlert {
        session: s.to_owned(),
        kind: k.to_owned(),
    };
    if display.starts_with("[owner] ") && display.contains(" won't do: ") {
        return key("", "owner_wont_do");
    }
    if let Some((_, s, k)) = DISPLAY_KINDS
        .iter()
        .find(|(p, _, _)| display.starts_with(p))
    {
        return key(s, k);
    }
    let (session, rest) = match display.strip_prefix('[').and_then(|r| r.split_once("]: ")) {
        Some((s, r)) => (s, r),
        None => ("", display),
    };
    let kind = rest.split(':').next().unwrap_or(rest).trim();
    // `fleet-poll.py` token_alerts: `[s]: token <rule>: <detail>`.
    let kind = if kind.starts_with("token ") {
        "token"
    } else {
        kind
    };
    key(session, kind)
}

fn wake_target(phrase: &str) -> Option<String> {
    let rest = phrase
        .strip_prefix("dry-run: would send to ")
        .or_else(|| phrase.strip_prefix("sent to "))?;
    let target = rest.split([':', ' ']).next()?;
    (!target.is_empty()).then(|| target.to_owned())
}

/// The state key that says [`seed_live_offsets`] already ran.
pub const LIVE_OFFSETS_SEEDED: &str = "shadow_live_offsets_seeded";

/// Sets `pm_offset` and `events_offset` in the dry run's own `state` to the
/// current end of the live `pm-messages.jsonl` and `events.jsonl`, once
/// (marked by [`LIVE_OFFSETS_SEEDED`]), so the first read of the live queues
/// is not a catch-up burst (MB1595). With `keep_copied` (a fresh copy of the
/// live `poll-state.json`), an offset the copy carries, at or below the end,
/// is kept: it is the live poller's own cursor (#11826). It only stats the
/// live files; every write goes to `state`, through a temp file and rename.
/// Test: `shadow_plan_seeds_live_offsets_at_the_current_end_once`,
/// `shadow_restart_keeps_the_live_cursor_for_a_message_the_live_poller_has_not_read`.
fn seed_live_offsets(
    state: &std::path::Path,
    live: &std::path::Path,
    keep_copied: bool,
) -> Result<(), SchedError> {
    use serde_json::{Map, Value};
    use std::io::{Error, ErrorKind};
    // D64: only a missing file is an empty state; a bad one is an error and stays as it is.
    let mut doc: Map<String, Value> = match std::fs::read_to_string(state) {
        Ok(t) => serde_json::from_str(&t).map_err(|e| SchedError::Parse {
            what: state.display().to_string(),
            detail: e.to_string(),
        })?,
        Err(e) if e.kind() == ErrorKind::NotFound => Map::new(),
        Err(e) => return Err(SchedError::io(format!("read {}", state.display()), e)),
    };
    if doc.get(LIVE_OFFSETS_SEEDED) == Some(&Value::Bool(true)) {
        return Ok(());
    }
    // D64: only a missing live queue is offset 0; any other stat result that
    // is not a file is an error, and nothing is written.
    let end = |name: &str| -> Result<u64, SchedError> {
        let path = live.join(name);
        let what = || format!("stat {}", path.display());
        match std::fs::metadata(&path) {
            Ok(m) if m.is_file() => Ok(m.len()),
            Ok(_) => Err(SchedError::io(what(), Error::other("not a regular file"))),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
            Err(e) => Err(SchedError::io(what(), e)),
        }
    };
    // #11826: a reseed to the end dropped a message that arrived after the
    // live poller's last read and before the restarted shadow's first cycle.
    let offset = |doc: &Map<String, Value>, key: &str, end: u64| {
        let copied = doc.get(key).and_then(Value::as_u64);
        copied.filter(|o| keep_copied && *o <= end).unwrap_or(end)
    };
    let (pm, events) = (end("pm-messages.jsonl")?, end("events.jsonl")?);
    let (pm, events) = (
        offset(&doc, "pm_offset", pm),
        offset(&doc, "events_offset", events),
    );
    doc.insert("pm_offset".to_owned(), pm.into());
    doc.insert("events_offset".to_owned(), events.into());
    doc.insert(LIVE_OFFSETS_SEEDED.to_owned(), Value::Bool(true));
    let tmp = state.with_extension("json.tmp");
    let text = serde_json::to_string(&doc).map_err(|e| SchedError::Parse {
        what: state.display().to_string(),
        detail: e.to_string(),
    })?;
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, state))
        .map_err(|e| SchedError::io(format!("seed offsets {}", state.display()), e))
}

/// The dry run's own state file, in the scratch inbox.
pub const DRY_RUN_STATE: &str = "dry-run-state.json";
/// The dry run's copy of the svc_probe state, in the scratch inbox (#12294).
pub const SVC_PROBE_STATE_FILE: &str = "svc-probe-state.json";

/// Copies `live` over `own` through a temp file and rename when `fresh` or
/// `own` is absent; an absent `live` leaves `own` as it is.
///
/// # Errors
/// [`SchedError::Io`] when the copy fails for any other reason (the temp file is removed).
fn seed_file(live: &Path, own: &Path, fresh: bool) -> Result<(), SchedError> {
    if !fresh && own.exists() {
        return Ok(());
    }
    let mut tmp = own.as_os_str().to_owned();
    tmp.push(".seed");
    let tmp = PathBuf::from(tmp);
    match std::fs::copy(live, &tmp).and_then(|_| std::fs::rename(&tmp, own)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !tmp.exists() => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(SchedError::io(format!("seed {}", own.display()), e))
        }
    }
}

/// Builds the shadow dry-run for `now`; see the module doc.
///
/// # Errors
/// [`SchedError::Io`] when the scratch inbox cannot be made or the live state
/// cannot be copied (an absent live state is not an error: the dry run then
/// starts empty).
pub fn plan(
    layout: &Layout,
    poll: &PollJob,
    env: Vec<(String, String)>,
    now: i64,
) -> Result<(RunSpec, ShadowCtx), SchedError> {
    plan_with_seed(layout, poll, env, now, false)
}

/// [`plan`], reseeding the dry run's state from the live `poll-state.json`
/// when `fresh` (the first shadow run of a daemon process).
///
/// Why: window 3 (MB1595) opened with 15 replayed alerts. The restarted
/// shadow kept a state file written by an older binary that never raised
/// those kinds, so cycle 1 found none of the live poller's dedup keys.
/// What: `fresh` replaces the state file with a copy of the live one through
/// a temp file and rename; the copy carries no offsets marker, so the live
/// queue offsets are seeded again at the current end. Without a live state
/// the dry run keeps its own. A copy that fails is an error, never a stale
/// fallback: the engine retries the reseed on the next run. `fresh` also
/// reseeds the shadow's `token-watch-state.json` from the live one under the
/// live watcher's lock (`token::reseed`, #11826: window 6 replayed 30 token
/// alerts after a 13 h gap). The svc_probe state ([`svc_probe::state_path`])
/// and the gh_limit stamp ([`gh_limit::stamp_path`]) are seeded the same way
/// as the dry run's state, and `SVC_PROBE_STATE` and `GH_COOLDOWN_FILE` name
/// the copies (#12294). `gh-quota.json` is not seeded: the poll only writes it.
/// Test: `shadow_restart_reseeds_from_the_live_state`,
/// `window6_shadow_restart_reseeds_the_token_state`,
/// `shadow_restart_reseed_failure_is_an_error`,
/// `shadow_plan_seeds_the_svc_probe_state_and_gh_stamp`,
/// `shadow_seed_copy_failure_is_an_error`.
///
/// # Errors
/// As [`plan`], and when the reseed copy fails.
pub fn plan_with_seed(
    layout: &Layout,
    poll: &PollJob,
    mut env: Vec<(String, String)>,
    now: i64,
    fresh: bool,
) -> Result<(RunSpec, ShadowCtx), SchedError> {
    let dir = layout.shadow_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| SchedError::io(format!("create {}", dir.display()), e))?;
    // A copy made every run threw away what the dry run had seen, so every
    // cycle re-alerted everything the live state lacked: seed at a daemon
    // start (or when absent), then keep.
    let state = dir.join(DRY_RUN_STATE);
    let live_state = layout.root.join("inbox/poll-state.json");
    // #11826: a fresh copy carries the live poller's queue cursors.
    let copied = fresh && live_state.is_file();
    seed_file(&live_state, &state, fresh)?;
    // #12294: the svc_probe state and gh_limit stamp too, so the dry run reads its own copies.
    let lookup = |k: &str| {
        env.iter()
            .rev()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let svc_state = dir.join(SVC_PROBE_STATE_FILE);
    seed_file(
        &svc_probe::state_path(&layout.root, &lookup),
        &svc_state,
        fresh,
    )?;
    let gh_stamp = dir.join(gh_limit::STAMP_NAME);
    seed_file(
        &gh_limit::stamp_path(&layout.root, &lookup),
        &gh_stamp,
        fresh,
    )?;
    if fresh {
        // #11826: the token-watch state too, copied under the live lock.
        let live = layout.root.join("inbox").join(token::STATE_FILE);
        let own = dir.join(token::STATE_FILE);
        token::reseed(&live, &own, token::RESEED_LOCK_WAIT).map_err(|e| match e {
            token::StateError::Io { what, source } => {
                SchedError::io(format!("seed {what}"), source)
            }
            token::StateError::Shape { what, detail } => SchedError::Parse { what, detail },
        })?;
    }
    seed_live_offsets(&state, &layout.root.join("inbox"), copied)?;
    let stdout = dir.join("last-stdout.txt");
    std::fs::write(&stdout, b"")
        .map_err(|e| SchedError::io(format!("write {}", stdout.display()), e))?;
    env.retain(|(k, _)| {
        !matches!(
            k.as_str(),
            "ARCHITECT_INBOX_DIR"
                | "ARCHITECT_PROJECT_DIR"
                | "ARCHITECT_DRY_RUN_STATE"
                | "ARCHITECT_READ_INBOX_DIR"
                | "SVC_PROBE_STATE"
                | "GH_COOLDOWN_FILE"
        )
    });
    // #12294: the dry run's svc_probe state and gh_limit stamp are the seeded copies.
    env.push((
        "SVC_PROBE_STATE".to_owned(),
        svc_state.display().to_string(),
    ));
    env.push((
        "GH_COOLDOWN_FILE".to_owned(),
        gh_stamp.display().to_string(),
    ));
    env.push(("ARCHITECT_INBOX_DIR".to_owned(), dir.display().to_string()));
    // See MB1595: selftest, ctx-cycle and PM-message queues are read live.
    env.push((
        "ARCHITECT_READ_INBOX_DIR".to_owned(),
        layout.root.join("inbox").display().to_string(),
    ));
    env.push((
        "ARCHITECT_DRY_RUN_STATE".to_owned(),
        state.display().to_string(),
    ));
    env.push((
        "ARCHITECT_PROJECT_DIR".to_owned(),
        layout.root.display().to_string(),
    ));
    let spec = RunSpec {
        argv: poll.shadow_argv.clone(),
        cwd: layout.root.clone(),
        env,
        stdin: None,
        stdout: stdout.clone(),
        stderr: layout.job_log(POLL_JOB, &day_key(now)),
        timeout: Duration::from_secs(poll.timeout_s),
    };
    Ok((
        spec,
        ShadowCtx {
            stdout,
            interval_s: poll.every_s,
        },
    ))
}

/// The directory, beside `last-stdout.txt`, that keeps timed-out runs'
/// stdout as `<slot>.txt` (#13397).
pub const TIMEOUT_STDOUT_DIR: &str = "timeout-stdout";
/// The most timed-out stdout files kept; older slots are removed.
pub const TIMEOUT_STDOUT_KEEP: usize = 50;

/// Copies a timed-out run's stdout to [`TIMEOUT_STDOUT_DIR`]`/<slot>.txt`,
/// then drops all but the newest [`TIMEOUT_STDOUT_KEEP`].
///
/// Why: the next run's [`plan`] truncates `last-stdout.txt`, so the only
/// trace of why a run hit the timeout was lost (#13397, W2: 14 timeouts).
/// What: a copy, never a move; a failure is a warning, never a lost record.
/// Test: `timed_out_shadow_stdout_survives_the_next_run`.
fn keep_timeout_stdout(stdout: &std::path::Path, slot: i64) {
    let Some(dir) = stdout.parent().map(|d| d.join(TIMEOUT_STDOUT_DIR)) else {
        return;
    };
    let kept = std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::copy(stdout, dir.join(format!("{slot}.txt"))));
    if let Err(e) = kept {
        tracing::warn!(error = %e, slot, "timed-out shadow stdout not kept");
        return;
    }
    let mut slots: Vec<(i64, std::path::PathBuf)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let n = path.file_stem()?.to_str()?.parse().ok()?;
            Some((n, path))
        })
        .collect();
    slots.sort();
    let extra = slots.len().saturating_sub(TIMEOUT_STDOUT_KEEP);
    for (_, path) in slots.into_iter().take(extra) {
        let _ = std::fs::remove_file(path);
    }
}

/// Appends the record for a finished shadow run; a timed-out run's stdout
/// is kept first ([`keep_timeout_stdout`], #13397).
///
/// # Errors
/// [`SchedError::Io`] when `inbox/shadow-wakes.jsonl` cannot be written.
pub fn record(
    layout: &Layout,
    ctx: &ShadowCtx,
    result: &RunResult,
    slot: i64,
    start: i64,
) -> Result<(), SchedError> {
    if result.timed_out {
        keep_timeout_stdout(&ctx.stdout, slot);
    }
    let out = std::fs::read_to_string(&ctx.stdout).unwrap_or_default();
    let d = parse_decision(&out);
    let error = if result.timed_out {
        Some("timeout".to_owned())
    } else if let Some(e) = &result.error {
        Some(e.clone())
    } else if result.exit != Some(0) {
        Some(format!("exit {:?}", result.exit))
    } else if d.panes.is_none() {
        Some("no cycle line in the dry-run output".to_owned())
    } else {
        None
    };
    let mut keys: Vec<String> = d
        .alerts
        .iter()
        .map(|a| format!("{}|{}", a.session, a.kind))
        .collect();
    keys.sort();
    let rec = ShadowRecord {
        ts: iso(start as f64),
        job: POLL_JOB.to_owned(),
        slot,
        mode: "shadow".to_owned(),
        interval_s: ctx.interval_s,
        ok: error.is_none(),
        panes: d.panes,
        new: d.new,
        woken: d.woken,
        logged: d.logged,
        suppressed: d.suppressed,
        wake_target: d.wake.as_deref().and_then(wake_target),
        wake_phrase: d.wake,
        alerts: d.alerts,
        digest_sha: sha256_hex(keys.join("\n").as_bytes())[..12].to_owned(),
        error,
        haiku_woken: d.haiku_woken,
        alert_keys: d.keys,
        woken_keys: d.woken_keys,
        band_load15: d.band_load15,
        pm_intake: d.pm_intake,
        ledger: d.ledger,
    };
    append_jsonl(&layout.shadow_log(), &rec)
}
