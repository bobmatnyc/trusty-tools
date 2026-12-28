//! Per-verb help and `ta list` for the `ta` command line (#11742).
//!
//! Why: `ta ask --help` and `ta handoff --help` failed as usage errors, and
//! no command named the instances `ta ask` accepts. Kept apart from `cli` so
//! that file stays under the size cap.
//! What: [`verb_usage`] holds each hand-parsed verb's usage text,
//! [`wants_help`] decides when a verb's argv asks for it, and [`run_list`]
//! prints the instance homes.
//! Test: `subcommand_help_exits_zero_and_prints_usage`
//! (`tests/help_exit_code.rs`), `list_names_only_instance_homes`
//! (`tests/instance_list.rs`), `stopped_stays_stopped` (`tests/ask_daemon.rs`).

use anyhow::{Context, Result};

/// `ta ask`'s usage text.
const ASK_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " ask <instance> <question…>\n\n\
Ask an assistant instance one question and print its answer on stdout.\n\
The words after <instance> are joined into one question. The instance's\n\
daemon starts on demand; a cold start prints one progress line on stderr.\n\
The daemon exits when idle. Instances live in ~/trusty-agents/<instance>/;\n`",
    env!("TA_BIN_NAME"),
    " list` names them.\n\n\
Options:\n  \
-h, --help  Print this help. Only `ask --help` or `ask <instance> --help`\n              \
with nothing after it; anywhere else it is question text\n  \
--          Before the question: every later word is question text, so\n              \
`ask <instance> -- --help` asks \"--help\"\n  \
--kind brief  Right after <instance>: ask for a brief, run on the\n              \
instance's `[ask] brief_model` (else `[ask] model`)\n",
);

/// `ta handoff`'s usage text.
const HANDOFF_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " handoff <instance> --to tm|tc [--key <key>] [--] <task…>\n\n\
Hand one task from an assistant instance to trusty-mpm (tm) or trusty-code\n\
(tc). Prints one JSON line: the key, the target and the target's handle.\n\n\
Options:\n  \
--to tm|tc   Required; there is no default. tm sends into the instance's\n               \
durable `tm serve --stdio` session; tc runs `task.run` on the\n               \
shared tcode socket\n  \
--key <key>  Idempotency key; the same key again replays the first handoff.\n               \
Omitted, a new key is minted and printed\n  \
--resolve <key> [--note <text…>]\n               \
Instead of a handoff: mark the key's delegation dealt with, so it\n               \
is no longer listed as open. Nothing is sent or undone\n  \
--status <key>  Instead of a handoff: one JSON line with the key's ledger\n               \
record and, once dispatched, the target's live state\n  \
--result <key>  Instead of a handoff: the target's output when finished,\n               \
else `not finished` and the state. Neither sends anything or\n               \
writes a ledger. `--session <id> --to tm|tc` in place of <key>\n               \
reads an existing tm or tc session\n  \
--cancel <key>  Instead of a handoff: stop the key's dispatched work at its\n               \
target once (tm `session_stop`, which leaves the session\n               \
resumable; tc `session.cancel`) and record it. A cancelled key\n               \
never dispatches again\n  \
--           End of options; every later word is task text\n  \
-h, --help   Print this help\n",
);

/// `ta approve`'s usage text (#12453).
const APPROVE_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " approve <instance> <key> [--yes]\n\n\
Review, then dispatch, a handoff an assistant proposed with its\n\
`propose_handoff` tool. Without --yes it prints the proposal (key, target,\n\
project_dir, task) and dispatches nothing. With --yes the proposal's task,\n\
target and key are used as recorded; a proposal whose task does not match\n\
its hash, one whose earlier dispatch has an unknown outcome, or an instance\n\
with no project_dir is refused; an already dispatched one replays its first\n\
handle without a second dispatch. Prints one JSON line: the key, the target\n\
and the target's handle.\n\
Target `architect` needs no project_dir: it sends the request, with the\n\
assistant, thread, channel and [architect] authority, to the Architect once.\n\n\
Options:\n  --yes       Dispatch the proposal\n  -h, --help  Print this help\n",
);

/// `ta decline`'s usage text (#13350).
const DECLINE_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " decline <instance> <key>\n\n\
Decline a handoff or a write action (`pa-` id) an assistant proposed. The\n\
decline is recorded in the instance's approvals ledger, or for a write action\n\
in its pending-action store; it is never handed off or run, and a later\n\
`approve` of the key is refused. Declining a declined key again records\n\
nothing and prints the same line. A dispatched proposal, or an approved\n\
write action, cannot be declined.\n\
In chat, the owner's reply `decline <key>` or `cancel <key>` does the same.\n\
Prints one JSON line: the key and when it was declined.\n\n\
Options:\n  -h, --help  Print this help\n",
);

/// `ta list`'s usage text.
const LIST_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " list\n\n\
Print the assistant instances, one id per line. An instance is a directory\n\
under ~/trusty-agents/ (or $TA_ASSISTANTS_DIR) that holds instructions.md.\n\
A stopped instance's line reads `<id> (stopped)`.\n\n\
Options:\n  -h, --help  Print this help\n",
);

/// `ta mcp-serve`'s usage text.
const MCP_SERVE_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " mcp-serve\n\n\
Serve chat and dispatch_task as an MCP server on stdin and stdout.\n\n\
Options:\n  -h, --help  Print this help\n",
);

/// `ta ask-daemon`'s usage text.
const ASK_DAEMON_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " ask-daemon <instance>\n\n\
Run one instance's ask daemon. `",
    env!("TA_BIN_NAME"),
    " ask` starts it on demand; it exits when idle.\n\n\
Options:\n  -h, --help  Print this help\n",
);

/// `ta tui`'s usage text (#12453 I6).
const TUI_USAGE: &str = concat!(
    "Usage: ",
    env!("TA_BIN_NAME"),
    " tui [--url <server>]\n\n\
The Trusty Assistants chat in the terminal: the threads view (Projects or\n\
Threads), a thread's transcript with its work folded, and the message box.\n\
It is a client of the chat server the web page uses and opens no port.\n\n\
Options:\n  \
--url <server>  The chat server (default http://127.0.0.1:47617)\n  \
-h, --help      Print this help\n\n\
Keys: Tab toggles Projects/Threads, f filters by assistant, n starts a\n\
thread, Enter opens; in a thread Enter sends, Tab moves to the transcript\n\
(Enter opens a fold, o opens an image), Ctrl-P re-selects the project,\n\
Ctrl-T or Esc returns to the threads, Ctrl-C quits.\n",
);

/// A verb whose argv `ta` parses by hand and so owns its help text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    Ask,
    AskDaemon,
    Handoff,
    // #12453
    Approve,
    // #13350
    Decline,
    List,
    /// #13064.
    Status,
    McpServe,
    /// #12453.
    Stop,
    /// #12453.
    Agenda,
    Tui,
}

/// The usage text `<verb> --help` prints.
/// Test: `subcommand_help_exits_zero_and_prints_usage` (`tests/help_exit_code.rs`).
pub(crate) fn verb_usage(verb: Verb) -> &'static str {
    match verb {
        Verb::Ask => ASK_USAGE,
        Verb::AskDaemon => ASK_DAEMON_USAGE,
        Verb::Handoff => HANDOFF_USAGE,
        Verb::Approve => APPROVE_USAGE,
        Verb::Decline => DECLINE_USAGE,
        Verb::List => LIST_USAGE,
        Verb::Status => crate::cli_status::STATUS_USAGE,
        Verb::McpServe => MCP_SERVE_USAGE,
        Verb::Stop => crate::cli_lifecycle::STOP_USAGE,
        Verb::Agenda => crate::cli_lifecycle::AGENDA_USAGE,
        Verb::Tui => TUI_USAGE,
    }
}

/// Whether a verb's argv tail asks for help.
///
/// Why (#11742): a help word inside a question or task text is that text,
/// not a request for usage; only the flag region may ask for help.
/// What: `ask`, `stop`, `agenda` — the first word, or the word after the
/// instance when it is the last word. `handoff` — the instance slot or a word in the flag
/// region, which ends at `--` or the first word that is not `--to`/`--key`
/// (with their values). Other verbs take no free text: any word before `--`.
/// Test: `cli::tests::help_words_before_the_terminator_ask_for_help`.
pub(crate) fn wants_help(verb: Verb, tail: &[String]) -> bool {
    let is_help = |w: &String| w == "--help" || w == "-h";
    match verb {
        // #12453: agenda text may hold a help word; only the first word, or
        // the word after the instance when it is the last word, asks for help.
        Verb::Ask | Verb::Stop | Verb::Agenda => match tail {
            [first, ..] if is_help(first) => true,
            [_, second] => is_help(second),
            _ => false,
        },
        Verb::Handoff => {
            let Some((instance, mut words)) = tail.split_first() else {
                return false;
            };
            if is_help(instance) {
                return true;
            }
            loop {
                match words {
                    [w, ..] if is_help(w) => return true,
                    [w, _, ..] if w == "--to" || w == "--key" => words = &words[2..],
                    [w, ..] if w.starts_with("--to=") || w.starts_with("--key=") => {
                        words = &words[1..];
                    }
                    _ => return false,
                }
            }
        }
        Verb::AskDaemon
        | Verb::Approve
        | Verb::Decline
        | Verb::List
        | Verb::Status
        | Verb::McpServe
        | Verb::Tui => tail.iter().take_while(|w| w.as_str() != "--").any(is_help),
    }
}

/// `ta list`: print each instance id on stdout, one per line.
///
/// Why (#11742): the names `ta ask` accepts were visible nowhere.
/// What: lists [`crate::assistants::list_instances`] under
/// [`crate::assistants::assistants_root`]. With none, prints one line on
/// stderr naming the root and exits 0, so stdout stays a plain list. A
/// stopped instance prints as `<id> (stopped)` (#12453).
/// Test: `list_names_only_instance_homes`, `list_on_an_empty_root_says_so`
/// (`tests/instance_list.rs`).
pub(crate) fn run_list() -> Result<()> {
    let root = crate::assistants::assistants_root()?;
    let ids = crate::assistants::list_instances(&root)
        .with_context(|| format!("cannot read the assistants directory {}", root.display()))?;
    if ids.is_empty() {
        eprintln!(
            "no assistant instances under {}; an instance is a directory there holding {}",
            root.display(),
            crate::assistants::INSTRUCTIONS_FILE
        );
    }
    for id in ids {
        let home = crate::assistants::AssistantHome::under(&root, id.clone());
        match crate::lifecycle::stop_state(&home) {
            crate::lifecycle::StopState::Running => println!("{id}"),
            crate::lifecycle::StopState::Stopped { .. } => println!("{id} (stopped)"),
        }
    }
    Ok(())
}

/// The message and exit status of a refused `ta plan|tasks|contacts|okg|settings`
/// request, or `None` for any other error.
///
/// Why: each of these verbs exits 2 on a refusal so the console can tell it
/// from a failure (#12835, #13437, #13436); #14063 adds `settings` and moved
/// the checks here so `cli.rs` does not grow.
/// What: the first refusal `e` downcasts to, with that verb's exit status.
/// Test: `an_invalid_rule_exits_2_with_a_message` (`tests/plan_cli.rs`).
pub(crate) fn refusal_exit(e: &anyhow::Error) -> Option<(String, u8)> {
    if let Some(r) = e.downcast_ref::<crate::plan::PlanError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::plan::EXIT_REFUSED));
    }
    if let Some(r) = e.downcast_ref::<crate::tasks::TaskError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::tasks::EXIT_REFUSED));
    }
    if let Some(r) = e.downcast_ref::<crate::contacts::ContactError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::contacts::EXIT_REFUSED));
    }
    if let Some(r) = e.downcast_ref::<crate::okg_read::OkgReadError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::okg_read::EXIT_REFUSED));
    }
    // #14391
    if let Some(r) = e.downcast_ref::<crate::okg_import::ImportMailError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::okg_import::EXIT_REFUSED));
    }
    // #14482
    if let Some(r) = e.downcast_ref::<crate::okg_import::drive::DriveError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::okg_import::EXIT_REFUSED));
    }
    // #14462
    if let Some(r) = e.downcast_ref::<crate::okg_import::contacts::ContactsError>() {
        return r
            .is_refusal()
            .then(|| (r.to_string(), crate::okg_import::EXIT_REFUSED));
    }
    let r = e.downcast_ref::<crate::settings::SettingsError>()?;
    r.is_refusal()
        .then(|| (r.to_string(), crate::settings::EXIT_REFUSED))
}
