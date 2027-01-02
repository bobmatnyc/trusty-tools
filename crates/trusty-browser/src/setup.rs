//! `setup`: one guided run for a first install, a rerun, an upgrade and a repair (#14847).
//!
//! Why: the manual route had four commands and no check, and it stopped on a
//! Mac without the release certificate.
//! What: [`run`] takes the steps in order: the broker and the extension files,
//! the Chrome clicks with Connect, the MCP choice, and the check of
//! [`crate::link_check`]. Each step reads the real state first and passes over
//! what is done, so an interrupted run goes on by itself; Ctrl-C therefore keeps
//! its normal meaning and no handler is installed. One thing is remembered: a no
//! to the MCP question, as the file [`MCP_DECLINED`] in the state folder, because
//! no other state shows it (#14978). Progress is not saved.
//! It never signs, revokes, unpairs or reads a Chrome profile file. A broker of
//! an old build is restarted at once, also with agents attached (owner decision
//! of 31 December 2026 in #14847).
//! Test: `tests/setup.rs`.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::cli_operator::{exchange, operator_frame, reply_ok};
use crate::codesign::{MCP_BINARY, mcp_sibling};
use crate::install_host::{self, shquote};
use crate::launchd::{self, LABEL, Layout, Presence};
use crate::link_check::{self, LinkError};
use crate::pyjson::Json;
use crate::setup_machine::{Machine, changed};
use crate::versions;

/// How often a started broker is looked for, [`START_PAUSE`] apart (20 s).
pub const START_TRIES: u32 = 40;
const START_PAUSE: Duration = Duration::from_millis(500);
/// How often a Connect is looked for, [`CONNECT_PAUSE`] apart (5 minutes).
pub const CONNECT_TRIES: u32 = 300;
const CONNECT_PAUSE: Duration = Duration::from_secs(1);
/// How often the check is repeated after a broker start, while Chrome reconnects:
/// the extension tries again at least once a minute.
pub const RECONNECT_TRIES: u32 = 14;
const RECONNECT_PAUSE: Duration = Duration::from_secs(5);

/// The record of a no to the MCP question; its presence is the answer.
pub const MCP_DECLINED: &str = "setup-mcp-declined";

const UNSIGNED: &str = "This program does not have the Trusty release signature, so after each upgrade macOS can ask for your Keychain password until you choose Always Allow.";
const RESTARTING: &str = "Restarting the broker on the new build: attached agents lose their browser session and must connect again; your Chrome connections stay.";

/// Why `setup` did not finish; each message ends with the next action.
#[derive(Debug, thiserror::Error)]
pub enum SetupError {
    /// launchd and the Chrome paths exist on macOS only.
    #[error("It needs macOS and Google Chrome.")]
    NotMac,
    /// A file or job that Trusty Browser did not write.
    #[error(
        "{0}. Nothing was changed. Look at it, and remove it if you do not need it; then run `trusty-browser setup` again."
    )]
    Foreign(String),
    /// A broker answers that launchd does not run for us.
    #[error(
        "A broker runs that was not started by this install. Stop it, then run `trusty-browser setup` again."
    )]
    UnmanagedBroker,
    /// Files or launchd refused.
    #[error(
        "The broker could not be registered: {0}. Correct that, then run `trusty-browser setup` again."
    )]
    Register(String),
    /// The broker accepts a connection and answers nothing usable.
    #[error("The broker gives no usable answer. If macOS shows a Keychain dialog, choose Always Allow. If it shows none, run `trusty-browser install-service --no-sign`, which restarts the broker. Then run `trusty-browser setup` again. Its log is {}.", .0.display())]
    Silent(PathBuf),
    /// The new broker did not come up.
    #[error("The broker did not start on this build. If macOS shows a Keychain dialog, choose Always Allow, then run `trusty-browser setup` again. Its log is {}.", .0.display())]
    NotStarted(PathBuf),
    /// Nobody clicked Connect in time.
    #[error("No Chrome profile connected in time. {0} Then run `trusty-browser setup` again.")]
    NoConnect(&'static str),
    /// The person said yes, but the entry could not be written.
    #[error("The MCP server was not registered: {0}. Register it with: {1}")]
    Mcp(String, String),
    /// The person said no, but the answer could not be saved.
    #[error(
        "Your no to the MCP question could not be saved in {0}: {1}. The MCP server is not registered. Correct that, then run `trusty-browser setup` again."
    )]
    McpRecord(String, String),
    /// The check failed; its lines are printed already.
    #[error(
        "The connection is not proven. Follow the line above, then run `trusty-browser check`."
    )]
    NotProven,
}

/// Run every step that is not done, then prove the connection.
///
/// Why: one command for each situation, which ends with a proof or a cause.
/// What: `Ok` only when every checked profile answered and nothing that the
/// person asked for failed. A failure in the MCP step does not stop the check.
/// Test: `a_clean_install_ends_with_a_proven_connection`,
/// `a_second_run_writes_nothing_and_calls_no_launchctl`.
pub fn run(layout: &Layout, mac: &dyn Machine) -> Result<(), SetupError> {
    if !cfg!(target_os = "macos") {
        return Err(SetupError::NotMac);
    }
    let started = broker_step(layout, mac)? || lately(&layout.state, mac);
    let fresh = connect_step(&layout.state, mac)?;
    let mcp = mcp_step(layout, mac);
    check_step(&layout.state, mac, started, &fresh)?;
    mcp
}

/// The broker started so lately that Chrome can still be on its way back.
///
/// Why: `tctl` runs the broker step in an earlier call, and that restart needs the
/// same wait for Chrome as one made here (#14979).
/// What: true within one whole reconnect wait of the start.
/// Test: `a_restart_by_an_earlier_call_is_checked_until_chrome_returns`,
/// `a_profile_gone_long_before_is_answered_at_once`.
fn lately(state: &Path, mac: &dyn Machine) -> bool {
    mac.listener(state).is_ok_and(|(_, started)| {
        let age = SystemTime::now().duration_since(started);
        age.unwrap_or_default() < RECONNECT_PAUSE * RECONNECT_TRIES
    })
}

fn log(state: &Path) -> PathBuf {
    state.join("service.stderr.log")
}

/// One read-only operator question; `None` when no broker listens.
fn ask_broker(state: &Path, verb: &str) -> Result<Option<Json>, SetupError> {
    let silent = || SetupError::Silent(log(state));
    let frame = operator_frame(verb, None).map_err(|_| silent())?;
    match exchange(&state.join("operator.sock"), &frame) {
        Ok(reply) if reply_ok(&reply) => Ok(Some(reply)),
        Ok(_) => Err(silent()),
        // A broker that hangs, for example behind a Keychain dialog.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Err(silent())
        }
        Err(_) => Ok(None),
    }
}

/// A broker answers, and it runs `layout.exe` as that file was at `since`.
///
/// Why: a file's change time can move without a new build, and an old build can
/// start after it (#14980).
/// What: when the broker and the file both have a build, the build decides; only
/// without one on either side does the start time.
/// Test: `a_broker_of_the_same_build_is_not_restarted_for_a_new_file_time`,
/// `a_broker_of_another_build_is_restarted_whatever_its_start_time`,
/// `a_broker_without_a_build_is_known_by_its_age`.
fn current(layout: &Layout, mac: &dyn Machine, since: SystemTime) -> bool {
    let (state, exe) = (&layout.state, &layout.exe);
    mac.broker(state)
        .is_ok_and(|p| match versions::same_build(state, exe) {
            Some(same) => same && p.exe == *exe,
            None => p.runs(exe, since),
        })
}

/// Step 2: the native hosts, the extension folder and a broker on this build.
///
/// Why: a new binary beside an old broker looks installed, so the running
/// process decides ([`current`]), not the files alone.
/// What: returns whether a broker was started or restarted. All files ours and a
/// current broker: no write, no `launchctl`. A current broker with a missing
/// file: only the file is written. Otherwise [`launchd::register_as_is`], which
/// restarts a loaded job, and a wait for the new process. A broker without a usable
/// answer is restarted only when [`outlived`] allows it.
/// Test: `an_old_broker_restarts_with_and_without_agents`,
/// `a_stuck_broker_older_than_the_program_is_restarted_once`,
/// `a_foreign_host_file_is_named_and_nothing_changes`,
/// `a_broker_that_does_not_come_back_is_not_a_success`.
fn broker_step(layout: &Layout, mac: &dyn Machine) -> Result<bool, SetupError> {
    let register = |e: io::Error| SetupError::Register(e.to_string());
    let state = &layout.state;
    let (plist, hosts) =
        launchd::registration(layout).map_err(|e| SetupError::Foreign(e.to_string()))?;
    let published = crate::assets::holds_own(state);
    // Read once: a start must not be compared with a change that it caused itself.
    let since = changed(&layout.exe).map_err(register)?;
    let (up, stuck) = match ask_broker(state, "pairings") {
        Ok(reply) => (reply.is_some(), false),
        Err(_) => {
            outlived(layout, mac, since)?;
            (true, true)
        }
    };
    if up && plist == Presence::Absent {
        return Err(SetupError::UnmanagedBroker);
    }
    if up && !stuck && plist == Presence::Ours && current(layout, mac, since) {
        if !(hosts && published) {
            crate::assets::extension_path(state).map_err(register)?;
            let dir = install_host::default_directory(&layout.home).map_err(register)?;
            install_host::install(state, &dir, &layout.exe).map_err(register)?;
        }
        mac.say("Broker: running on this build.");
        return Ok(false);
    }
    if up {
        mac.say(RESTARTING);
    }
    launchd::register_as_is(layout, mac.launchctl()).map_err(|e| refused(layout, mac, &e))?;
    if !(mac.signed(&layout.exe) && mac.signed(&mcp_sibling(&layout.exe))) {
        mac.say(UNSIGNED);
    }
    for _ in 0..START_TRIES {
        if current(layout, mac, since) && ask_broker(state, "pairings")?.is_some() {
            mac.say("Broker: running on this build. It starts at login.");
            return Ok(true);
        }
        mac.pause(START_PAUSE);
    }
    Err(SetupError::NotStarted(log(state)))
}

/// `Ok` when a broker without a usable answer is our own job and outlived an upgrade.
///
/// Why: such a broker cannot tell its build, and an upgrade must still replace it
/// (#14979); a current one can wait behind a Keychain dialog that a restart repeats.
/// What: the job comes from our plist, its pid is the process on `operator.sock`, and
/// that process started before the program file changed at `since`. Everything else
/// is the error that says so; an age that cannot be read counts as no proof.
/// Test: `a_stuck_broker_older_than_the_program_is_restarted_once`,
/// `a_broker_that_gives_no_usable_answer_is_not_restarted_blindly`,
/// `a_stuck_broker_that_is_not_our_job_is_left_alone`,
/// `a_stuck_broker_of_unknown_age_is_left_alone`.
fn outlived(layout: &Layout, mac: &dyn Machine, since: SystemTime) -> Result<(), SetupError> {
    let silent = || SetupError::Silent(log(&layout.state));
    let job = job(layout, mac).map_err(|e| SetupError::Register(e.to_string()))?;
    match field(&job, "path = ") {
        Some(file) if Path::new(file) == launchd::plist_path(layout) => {}
        Some(file) => {
            let text = format!("A different launchd job owns {LABEL} ({file})");
            return Err(SetupError::Foreign(text));
        }
        None => return Err(SetupError::UnmanagedBroker),
    }
    let (pid, started) = mac.listener(&layout.state).map_err(|_| silent())?;
    if field(&job, "pid = ").and_then(|p| p.parse().ok()) != Some(pid) {
        return Err(SetupError::UnmanagedBroker);
    }
    if started < since {
        Ok(())
    } else {
        Err(silent())
    }
}

/// What launchd says about the job behind our label.
fn job(layout: &Layout, mac: &dyn Machine) -> io::Result<launchd::Outcome> {
    let target = format!("gui/{}/{LABEL}", layout.uid);
    mac.launchctl().run(&["print", &target])
}

/// The first value of `name` in the output of `launchctl print`.
fn field<'a>(job: &'a launchd::Outcome, name: &str) -> Option<&'a str> {
    job.stdout.lines().find_map(|l| l.trim().strip_prefix(name))
}

/// Name the other job behind a label refusal; every other failure keeps its text.
fn refused(layout: &Layout, mac: &dyn Machine, e: &launchd::LaunchdError) -> SetupError {
    let text = e.to_string();
    if !text.starts_with("A different launchd job owns") {
        return SetupError::Register(text);
    }
    let job = job(layout, mac).unwrap_or_default();
    let file = field(&job, "path = ").unwrap_or("its file is unknown");
    SetupError::Foreign(format!("{text} ({file})"))
}

/// The profiles with an active grant, and the accounts that are paired without one.
struct Links {
    connected: Vec<(String, String)>,
    waiting: Vec<String>,
}

fn links(state: &Path) -> Result<Links, SetupError> {
    let rows = |verb: &str| match ask_broker(state, verb)?.and_then(|r| r.get(verb).cloned()) {
        Some(Json::Array(rows)) => Ok(rows),
        _ => Err(SetupError::Silent(log(state))),
    };
    let text = |row: &Json, k: &str| {
        let value = row.get(k).and_then(Json::as_str);
        value.unwrap_or_default().to_owned()
    };
    let active: HashSet<String> = rows("grants")?
        .iter()
        .filter(|g| text(g, "state") == "active")
        .map(|g| text(g, "profile"))
        .collect();
    let (connected, waiting): (Vec<_>, Vec<_>) = rows("pairings")?
        .iter()
        .map(|p| (text(p, "profile"), text(p, "email")))
        .partition(|(id, _)| active.contains(id));
    Ok(Links {
        connected,
        waiting: waiting.into_iter().map(|(_, email)| email).collect(),
    })
}

/// Steps 3 and 4: what only a person can click in Chrome, and the wait for Connect.
///
/// Why: before Connect the extension never calls the broker, so a grant is the
/// first sign that it is loaded.
/// What: returns the profiles that connected in this run. A connected profile
/// ends the step at once. Without a terminal the clicks are printed and nobody
/// is waited for. The clipboard is written only after Enter.
/// Test: `the_clipboard_is_written_only_after_enter`,
/// `without_a_terminal_it_asks_nothing_and_does_not_wait`,
/// `a_connect_that_never_comes_ends_with_the_cause`.
fn connect_step(state: &Path, mac: &dyn Machine) -> Result<Vec<String>, SetupError> {
    let links = links(state)?;
    let folder = state.join("extension");
    let folder = folder.display().to_string();
    if !links.connected.is_empty() {
        for (_, email) in &links.connected {
            mac.say(&format!("Chrome: {email} is connected."));
        }
        mac.say(&format!(
            "To connect another Chrome profile, load {folder} there and click Connect."
        ));
        return Ok(Vec::new());
    }
    mac.say("The next clicks in Chrome are yours.");
    mac.say(
        "The Chrome profile must be signed in to a Google account; without one it cannot connect.",
    );
    if links.waiting.is_empty() {
        mac.say("1. In that profile, open chrome://extensions and turn on Developer mode.");
        mac.say("2. Click Load unpacked, press Cmd+Shift+G, paste this folder, press Enter and click Select:");
        mac.say(&format!("   {folder}"));
        mac.say("3. Click the puzzle icon, then Trusty Browser, then Connect, then Allow.");
        offer_copy(&folder, mac);
    } else {
        let who = links.waiting.join(", ");
        mac.say(&format!("Known but not connected now: {who}."));
        mac.say("Open that profile, click the puzzle icon, then Trusty Browser, then Connect, then Allow.");
        mac.say(&format!(
            "If Trusty Browser is not there, load {folder} again at chrome://extensions."
        ));
    }
    if !mac.interactive() {
        return Ok(Vec::new());
    }
    wait_for_connect(state, mac)
}

fn offer_copy(folder: &str, mac: &dyn Machine) {
    if !mac.interactive() {
        return;
    }
    let answer = mac.ask("Press Enter to copy the folder path, or type n: ");
    if answer.as_deref() != Some("") {
        return;
    }
    mac.say(match mac.copy(folder) {
        Ok(()) => "The path is on your clipboard.",
        Err(_) => "The path could not be copied. Select it above.",
    });
}

/// Why: the broker lists a grant a moment before the extension has stored it, and a
/// call in between is answered `UnknownGrant`, which ends the new grant (#14978).
/// What: polls for a grant, then waits one more [`CONNECT_PAUSE`] before it returns.
/// Test: `the_check_waits_until_chrome_has_stored_the_new_grant`.
fn wait_for_connect(state: &Path, mac: &dyn Machine) -> Result<Vec<String>, SetupError> {
    mac.say("Waiting up to 5 minutes for Connect. Ctrl-C stops; `trusty-browser setup` goes on from here later.");
    let audit = crate::audit::Audit::new(state).path().to_path_buf();
    let mut seen = std::fs::metadata(&audit).map_or(0, |m| m.len());
    let mut hint = "If the popup shows \"No signed-in Chrome account\", sign in to Chrome in that profile. If it shows \"could not reach its local service\", use Google Chrome from /Applications. If you did not click Allow, click Connect again.";
    for _ in 0..CONNECT_TRIES {
        let connected = links(state)?.connected;
        if !connected.is_empty() {
            for (_, email) in &connected {
                mac.say(&format!("Chrome: {email} is connected."));
            }
            mac.pause(CONNECT_PAUSE);
            return Ok(connected.into_iter().map(|(id, _)| id).collect());
        }
        if let Some(cause) = refusal_since(&audit, &mut seen).filter(|c| *c != hint) {
            hint = cause;
            mac.say(cause);
        }
        mac.pause(CONNECT_PAUSE);
    }
    Err(SetupError::NoConnect(hint))
}

/// What the broker refused since byte `seen` of its audit log, as an action for the person.
///
/// Why: the broker knows why it refused a Connect; the popup shows only a short text.
/// What: the newest `refused` line of `enrollment` with a known reason; moves
/// `seen` past the complete lines. A log that was rotated is read from its start.
/// Test: `a_refused_connect_names_its_cause`.
fn refusal_since(audit: &Path, seen: &mut u64) -> Option<&'static str> {
    let text = std::fs::read(audit).ok()?;
    let from = usize::try_from(*seen).ok().filter(|n| *n <= text.len());
    let fresh = &text[from.unwrap_or(0)..];
    let whole = fresh.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    *seen = (from.unwrap_or(0) + whole) as u64;
    fresh[..whole]
        .split(|b| *b == b'\n')
        .rev()
        .find_map(|line| {
            let row = Json::parse(line).ok()?;
            let is = |k: &str, v: &str| row.get(k).and_then(Json::as_str) == Some(v);
            if !(is("event", "refused") && is("site", "enrollment")) {
                return None;
            }
            action(row.get("reason").and_then(Json::as_str)?)
        })
}

fn action(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "host_parent_not_chrome" | "host_chrome_update_pending" => {
            "Connect was refused: Chrome was updated while open, or this is another browser. Quit Google Chrome, open it again, then click Connect."
        }
        "host_unsafe_flag" => {
            "Connect was refused: Chrome was started with an automation or debug flag. Quit Chrome, start it normally, then click Connect."
        }
        "host_codesign" => {
            "Connect was refused: the signature check of Chrome failed. Install Google Chrome again, then click Connect."
        }
        "host_not_native_host" | "host_timeout" => {
            "Connect was refused: the broker could not verify the caller. Quit Chrome, open it again, then click Connect."
        }
        _ => return None,
    })
}

/// Whether `tm` has an entry of our name; `None` when it gives no clear answer.
fn registered(mac: &dyn Machine) -> Option<bool> {
    match mac.tm(&["mcp", "get", MCP_BINARY]) {
        Ok(o) if o.code == 0 => Some(true),
        Ok(o) if o.stderr.contains("not found") => Some(false),
        _ => None,
    }
}

/// Step 5: the MCP server, only after a yes.
///
/// Why: an MCP server gives every agent of that client the browser, so nothing
/// registers it unasked (#14847), and an entry that exists is the person's own.
/// What: `tm` owns its configuration, so its own commands read and write it.
/// Without `tm`, without a terminal or without a yes, the commands are printed.
/// A no, also by Enter, is kept in [`MCP_DECLINED`] and not asked again (#14978);
/// the end of the input is no answer. A record that cannot be read counts as a no.
/// Test: `the_mcp_server_needs_a_yes`, `a_no_to_the_mcp_server_is_remembered`,
/// `a_no_that_cannot_be_saved_is_not_a_success`,
/// `an_unclear_second_answer_of_tm_adds_nothing`, `an_existing_mcp_entry_is_kept_without_a_question`,
/// `a_failed_mcp_registration_is_not_a_success`.
fn mcp_step(layout: &Layout, mac: &dyn Machine) -> Result<(), SetupError> {
    let server = mcp_sibling(&layout.exe);
    if !server.is_file() {
        mac.say(&format!(
            "Agents: {} is missing, so no MCP server can be registered. Install trusty-browser again.",
            server.display()
        ));
        return Ok(());
    }
    let path = server.to_string_lossy();
    let command = format!("tm mcp add {MCP_BINARY} {}", shquote(&path));
    let manual = || {
        mac.say("Agents: the MCP server is not registered. To let agents use the browser, run one of these, then restart the client:");
        mac.say(&format!("   {command}"));
        mac.say(&format!(
            "   claude mcp add --scope user {MCP_BINARY} -- {}",
            shquote(&path)
        ));
        Ok(())
    };
    let kept = || {
        mac.say(&format!(
            "Agents: tm already has an entry {MCP_BINARY}; it stays as it is."
        ));
        Ok(())
    };
    match registered(mac) {
        Some(true) => return kept(),
        Some(false) if mac.interactive() => {}
        _ => return manual(),
    }
    let record = layout.state.join(MCP_DECLINED);
    // Only a clear "no such file" leads to the question.
    match record.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => return manual(),
    }
    let answer = mac.ask(
        "Let agents use this browser? A yes adds trusty-browser-mcp to tm's own MCP settings, for all tm sessions. [y/N] ",
    );
    match answer.map(|a| a.to_lowercase()).as_deref() {
        Some("y" | "yes") => {}
        Some("" | "n" | "no") => {
            install_host::write_owned(&record, "no\n", 0o600)
                .map_err(|e| SetupError::McpRecord(record.display().to_string(), e.to_string()))?;
            return manual();
        }
        // The input ended, or the answer is neither: nothing to remember.
        _ => return manual(),
    }
    // `tm mcp add` replaces an entry, so only a clear "not there" leads to it.
    match registered(mac) {
        Some(false) => {}
        Some(true) => return kept(),
        None => return manual(),
    }
    let failed = |why: &str| SetupError::Mcp(why.trim().to_owned(), command.clone());
    match mac.tm(&["mcp", "add", MCP_BINARY, &path]) {
        Ok(o) if o.code == 0 => {}
        Ok(o) => return Err(failed(&o.stderr)),
        Err(e) => return Err(failed(&e.to_string())),
    }
    if registered(mac) != Some(true) {
        return Err(failed("tm does not list it after the add"));
    }
    mac.say("Agents: registered with tm. Restart your tm sessions to use it.");
    Ok(())
}

/// Step 6: prove the profiles that connected in this run, else every connected one.
///
/// Why: only an answer from Chrome itself is a connection.
/// What: after a start the extension needs a moment to come back, so a
/// disconnected profile is asked again for a bounded time.
/// Test: `a_restarted_broker_is_checked_until_chrome_returns`,
/// `a_profile_that_stays_away_is_not_a_success`.
fn check_step(
    state: &Path,
    mac: &dyn Machine,
    started: bool,
    fresh: &[String],
) -> Result<(), SetupError> {
    let look = || match fresh {
        [] => link_check::check(state, None),
        ids => ids
            .iter()
            .flat_map(|id| link_check::check(state, Some(id)))
            .collect(),
    };
    let mut rows = look();
    let tries = if started { RECONNECT_TRIES } else { 0 };
    for _ in 0..tries {
        if !rows
            .iter()
            .any(|r| r.result == Err(LinkError::Disconnected))
        {
            break;
        }
        mac.pause(RECONNECT_PAUSE);
        rows = look();
    }
    for row in &rows {
        mac.say(&row.to_string());
    }
    if link_check::proven(&rows) {
        Ok(())
    } else {
        Err(SetupError::NotProven)
    }
}
