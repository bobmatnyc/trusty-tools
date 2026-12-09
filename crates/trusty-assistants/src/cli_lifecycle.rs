//! `ta stop`, `ta agenda` and `ta handoff --resolve` (#12453, item 2).
//!
//! Why: the CLI half of R11 — the only surfaces that stop an instance or
//! change its agenda. MCP and the console have no stop verb, and there is no
//! resume verb: stop is terminal, and removing `<home>/stopped.json` by hand
//! is the operator's escape. Kept apart from `cli` so that file stays under
//! the size cap.
//! What: [`run_stop`], [`run_agenda`] and [`run_resolve`], each parsing its
//! own argv tail, plus their usage texts.
//! Test: `stopped_stays_stopped`, `agenda_survives_idle_exit`,
//! `isolation_two_assistants` (`tests/ask_daemon.rs`).

use std::future::Future;

use anyhow::{Result, bail};
use chrono::{DateTime, NaiveDate, Utc};

use crate::ask::daemon::{AskDaemonError, resolve_home, stop_running_daemon};
use crate::assistants::AssistantHome;
use crate::cli::BIN_NAME;
use crate::lifecycle::agenda::{self, DoneOutcome};
use crate::lifecycle::{
    ConfirmOutcome, STOP_NONCE_TTL_SECS, StopRequestOutcome, confirm_stop, marker_path, refusal,
    request_stop,
};

/// `ta stop`'s usage text.
pub(crate) const STOP_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " stop <instance>\n       ",
    env!("TA_BIN_NAME"),
    " stop <instance> --confirm <nonce>\n\n\
Stop an assistant instance for good, in two steps. The first prints a nonce\n\
that expires after 120 s; a newer `stop` replaces it. The second, with that\n\
nonce, stops the instance and sends SIGTERM to its running daemon. A wrong,\n\
expired or replaced nonce changes nothing. Either step on a stopped instance\n\
signals its daemon again; a failed signal exits non-zero.\n\n\
Stop is terminal: a stopped instance refuses every ask, MCP chat, console ask\n\
and handoff, and `list` marks it (stopped). Nothing is deleted. There is no\n\
resume verb, and MCP and the console cannot stop an instance. To bring one\n\
back, remove <home>/stopped.json by hand.\n\n\
Options:\n  \
--confirm <nonce>  Confirm the stop printed by the first step\n  \
-h, --help         Print this help\n",
);

/// `ta agenda`'s usage text.
pub(crate) const AGENDA_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " agenda <instance> list\n       ",
    env!("TA_BIN_NAME"),
    " agenda <instance> add goal <text…>\n       ",
    env!("TA_BIN_NAME"),
    " agenda <instance> add commitment <text…> [--due <YYYY-MM-DD>]\n       ",
    env!("TA_BIN_NAME"),
    " agenda <instance> done <n>\n\n\
Keep an instance's goals and commitments. The open ones are shown to the\n\
instance on every ask, as data. A due date is shown only: nothing fires on\n\
it, and no reminder or timer runs. `list` numbers the items; `done <n>`\n\
marks item n done. A stopped instance's agenda can be listed, not changed.\n\n\
Options:\n  \
--due <date>  A commitment's due date, shown only\n  \
--            Before the text: every later word is text\n  \
-h, --help    Print this help\n",
);

/// `ta stop <instance> [--confirm <nonce>]`.
///
/// What: parses the argv tail, resolves the home and runs [`stop_instance`]
/// with the real clock and [`stop_running_daemon`].
/// Test: `stopped_stays_stopped`, `isolation_two_assistants` (`tests/ask_daemon.rs`).
pub(crate) async fn run_stop(rest: &[String]) -> Result<()> {
    let (id, nonce) = match rest {
        [id] => (id, None),
        [id, flag, nonce] if flag == "--confirm" => (id, Some(nonce.as_str())),
        [id, flag] if flag.starts_with("--confirm=") => (id, Some(&flag["--confirm=".len()..])),
        _ => bail!("usage: {BIN_NAME} stop <instance> [--confirm <nonce>]"),
    };
    let home = resolve_home(None, id)?;
    stop_instance(&home, nonce, Utc::now(), stop_running_daemon).await
}

/// The body of [`run_stop`], with the clock and the daemon signaller injected.
///
/// Why: #12453 — a stop whose daemon was not signalled must say so with a
/// non-zero exit, and a second `ta stop` must be able to retry the signal,
/// or an older daemon keeps serving older clients.
/// What: with no nonce, issues a nonce and prints the confirm command. With a
/// nonce, stops the instance. Once the instance is stopped (just now, or
/// earlier on either step), `signal` runs; its error is this call's error.
/// Any refusal is an error too.
/// Test: `cli_lifecycle::tests::a_failed_signal_is_an_error_and_the_stop_stands`,
/// `cli_lifecycle::tests::an_already_stopped_instance_is_signalled_again`.
async fn stop_instance<'a, S, F>(
    home: &'a AssistantHome,
    nonce: Option<&str>,
    now: DateTime<Utc>,
    signal: S,
) -> Result<()>
where
    S: FnOnce(&'a AssistantHome) -> F,
    F: Future<Output = Result<Option<u32>, AskDaemonError>> + 'a,
{
    let id = home.id();
    let Some(nonce) = nonce else {
        match request_stop(home, now)? {
            // #12453: re-signal, so a rerun retries a signal that failed.
            StopRequestOutcome::AlreadyStopped { reason } => {
                println!("`{id}` is already stopped: {reason}");
            }
            StopRequestOutcome::Issued(request) => {
                println!(
                    "To stop `{id}` for good, run this within {STOP_NONCE_TTL_SECS} s:\n  \
                     {BIN_NAME} stop {id} --confirm {}\n\
                     Stop is terminal: `{id}` will refuse every ask, chat and handoff until \
                     {} is removed by hand.",
                    request.nonce,
                    marker_path(home).display()
                );
                return Ok(());
            }
        }
        return report_signal(id.as_str(), signal(home).await);
    };
    match confirm_stop(home, nonce, now)? {
        // #12453: re-signal, so a rerun retries a signal that failed.
        ConfirmOutcome::AlreadyStopped { reason } => {
            println!("`{id}` is already stopped: {reason}");
        }
        ConfirmOutcome::Stopped => println!("stopped `{id}`"),
    }
    report_signal(id.as_str(), signal(home).await)
}

/// Print what signalling a stopped instance's daemon did.
// #12453: a failed signal is an error (non-zero exit); the stop stands.
fn report_signal(id: &str, signalled: Result<Option<u32>, AskDaemonError>) -> Result<()> {
    match signalled {
        Ok(Some(pid)) => println!("sent SIGTERM to its ask daemon (pid {pid})"),
        Ok(None) => println!("no ask daemon was running"),
        Err(e) => bail!(
            "`{id}` is stopped, but its running daemon was not signalled: {e}; it refuses \
             every ask; run `{BIN_NAME} stop {id}` again to retry the signal"
        ),
    }
    Ok(())
}

/// `ta agenda <instance> list|add|done …`.
///
/// What: `list` prints [`agenda::Agenda::render_list`]. `add goal|commitment`
/// and `done` refuse a stopped instance, then write under the agenda lock.
/// Test: `agenda_survives_idle_exit` (`tests/ask_daemon.rs`),
/// `lifecycle::tests::done_marks_the_numbered_item`.
pub(crate) fn run_agenda(rest: &[String]) -> Result<()> {
    let usage = || anyhow::anyhow!("usage: {BIN_NAME} agenda <instance> list|add|done …");
    let (Some(id), Some(verb)) = (rest.first(), rest.get(1)) else {
        return Err(usage());
    };
    let home = resolve_home(None, id)?;
    if verb == "list" && rest.len() == 2 {
        print!("{}", agenda::load(&home)?.render_list());
        return Ok(());
    }
    if let Some(reason) = refusal(&home) {
        bail!("{reason}");
    }
    let now = Utc::now();
    match (verb.as_str(), &rest[2..]) {
        ("add", [kind, words @ ..]) if kind == "goal" || kind == "commitment" => {
            let (text, due) = text_and_due(words)?;
            if kind == "goal" {
                if due.is_some() {
                    bail!("`--due` applies to a commitment, not a goal");
                }
                agenda::add_goal(&home, &text, now)?;
            } else {
                agenda::add_commitment(&home, &text, due, now)?;
            }
            println!("added {kind} to `{id}`");
        }
        ("done", [n]) => {
            let n: usize = n.parse().map_err(|_| usage())?;
            match agenda::mark_done(&home, n, now)? {
                DoneOutcome::Done => println!("marked item {n} of `{id}` done"),
                DoneOutcome::AlreadyDone => println!("item {n} of `{id}` was already done"),
            }
        }
        _ => return Err(usage()),
    }
    Ok(())
}

/// The text words joined, and an optional `--due <date>` / `--due=<date>`
/// taken from anywhere before a `--`.
fn text_and_due(words: &[String]) -> Result<(String, Option<NaiveDate>)> {
    let (mut text, mut due) = (Vec::new(), None);
    let mut iter = words.iter();
    while let Some(w) = iter.next() {
        let value = match w.as_str() {
            "--" => {
                text.extend(iter.by_ref().cloned());
                break;
            }
            "--due" => iter.next().cloned(),
            other if other.starts_with("--due=") => Some(other["--due=".len()..].to_string()),
            _ => {
                text.push(w.clone());
                continue;
            }
        };
        let Some(value) = value else {
            bail!("`--due` needs a date (YYYY-MM-DD)");
        };
        due = Some(
            NaiveDate::parse_from_str(&value, "%Y-%m-%d")
                .map_err(|_| anyhow::anyhow!("`--due {value}` is not a date (YYYY-MM-DD)"))?,
        );
    }
    Ok((text.join(" "), due))
}

/// `ta handoff <instance> --resolve <key> [--note <text…>]`; prints one JSON line.
/// Test: `stopped_stays_stopped` (`tests/ask_daemon.rs`),
/// `handoff::tests::flow_tests::resolve_records_once_and_refuses_unknown_keys`.
pub(crate) async fn run_resolve(id: &str, rest: &[String]) -> Result<()> {
    let (key, note) = match rest {
        [key] => (key, None),
        [key, flag, note @ ..] if flag == "--note" && !note.is_empty() => {
            (key, Some(note.join(" ")))
        }
        _ => bail!("usage: {BIN_NAME} handoff <instance> --resolve <key> [--note <text…>]"),
    };
    let home = resolve_home(None, id)?;
    let report = crate::handoff::resolve(&home, key, note.as_deref()).await?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

#[cfg(test)]
#[path = "cli_lifecycle_tests.rs"]
mod tests;
