//! The `ta` command line after the #11632 cut (`tagent` until the rename).
//!
//! Why: the PM orchestrator, REPL, workflow modes and the HTTP API (`--api`,
//! `--serve`, `--port`) were removed with the second harness, so the old
//! `runtime::run` dispatcher had nothing left to dispatch. What remains is the
//! stdio MCP server and the daemon-less `config` verbs, which were already
//! dispatched ahead of the old startup path.
//! What: [`run`] routes argv to `--version`, `--help`, `config …`,
//! `config profile …`, `mcp-serve`, `ask`, `ask-daemon`, `handoff` (#11650),
//! `approve` (#12453), `list` (#11742), `status` (#13064), `stop` or `agenda` (#12453), `tui` (#12453 I6), `okg ingest`
//! (#12453), `plan` (#12835), `tasks` (#13437), `contacts` (#13436), `settings` (#14063), `runner` (#12951) or `files` (the file store); anything else is a usage error. `<verb> --help` prints that verb's usage (#11742). No path
//! here opens a network listener; `tui` is an HTTP client of the chat server
//! only.
//! Test: `tests/version_provenance.rs`, `tests/help_exit_code.rs`,
//! `tests/config_mount.rs`, `tests/no_network_listener.rs`.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::cli_verbs::{Verb, run_list, verb_usage, wants_help};

/// How long process shutdown waits for background tasks after [`run`] returns.
///
/// Why (#3655): a runtime dropped at the end of `main` waits on the blocking
/// pool with no ceiling, so one task stuck in a syscall makes the binary
/// un-exitable. Healthy runs pay nothing — the wait returns as soon as the
/// pool drains.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// The binary's name, as the crate manifest's `[[bin]]` entry writes it.
///
/// Why: #11632 — the one source of truth for the name is `Cargo.toml`;
/// `build.rs` exports it, so nothing here restates it.
/// Test: `cli::tests::bin_name_is_the_manifest_name`.
pub const BIN_NAME: &str = env!("TA_BIN_NAME");

/// The usage text `--help` prints.
const USAGE: &str = concat!(
    env!("TA_BIN_NAME"),
    " — Trusty Assistants assistant core\n\nUsage:\n  ",
    env!("TA_BIN_NAME"),
    " --version             Print the version and the commit that built it\n  ",
    env!("TA_BIN_NAME"),
    " --help                Print this help\n  ",
    env!("TA_BIN_NAME"),
    " config <verb> …       Manage inference provider credentials (API keys)\n  ",
    env!("TA_BIN_NAME"),
    " config profile <verb> Show or set the user profile\n  ",
    env!("TA_BIN_NAME"),
    " mcp-serve             Serve chat and dispatch_task as a stdio MCP server\n  ",
    env!("TA_BIN_NAME"),
    " list                  List the assistant instances `ask` accepts\n  ",
    env!("TA_BIN_NAME"),
    " status [--all] [<instance>]\n                        The running ask daemons and the build each reports\n  ",
    env!("TA_BIN_NAME"),
    " ask <instance> <question…>\n                        Ask an assistant instance (starts its daemon on demand)\n  ",
    env!("TA_BIN_NAME"),
    " ask-daemon <instance> Run an instance's ask daemon (started by `ask`)\n  ",
    env!("TA_BIN_NAME"),
    " handoff <instance> --to tm|tc [--key <key>] [--] <task…>\n                        Hand a task to trusty-mpm or trusty-code; prints the handle\n  ",
    env!("TA_BIN_NAME"),
    " handoff <instance> --resolve <key> [--note <text…>]\n                        Mark a handoff dealt with; it is no longer listed as open\n  ",
    env!("TA_BIN_NAME"),
    " handoff <instance> --status|--result <key>\n                        Show a handoff's state or output; starts no run\n                        --result exits 0 result, 1 unknown key, 3 no result,\n                        4 state unavailable; --status exits 0, 1 or 4\n  ",
    env!("TA_BIN_NAME"),
    " stop <instance> [--confirm <nonce>]\n                        Stop an instance for good (two steps; no resume verb)\n  ",
    env!("TA_BIN_NAME"),
    " agenda <instance> list|add|done …\n                        Keep an instance's goals and commitments\n  ",
    env!("TA_BIN_NAME"),
    " approve <instance> <key> [--yes]\n                        Show a handoff or write action an assistant proposed; --yes runs it\n  ",
    env!("TA_BIN_NAME"),
    " decline <instance> <key>\n                        Decline a proposed handoff or write action; it never runs\n  ",
    env!("TA_BIN_NAME"),
    " tui [--url <server>]  The chat in the terminal, a client of the chat server\n  ",
    env!("TA_BIN_NAME"),
    " aws-sign-in status|start\n                        The assistants' AWS sign-in; start shows the approval code\n  ",
    env!("TA_BIN_NAME"),
    " okg ingest <instance> --root <dir> --source-id <id> [--ext …] [--exclude …]\n                        Ingest a document root into an assistant's OKG, no model turn\n  ",
    env!("TA_BIN_NAME"),
    " okg import-mail <instance> --account <sign-in> [--dry-run]\n                        Import the owner's sent mail into an assistant's OKG\n  ",
    env!("TA_BIN_NAME"),
    " okg import-drive <instance> --account <sign-in> --leave-out <list> (--dry-run --list-file|--accepted) <file>\n                        Import the owner's Drive documents into an assistant's OKG\n  ",
    env!("TA_BIN_NAME"),
    " okg import-contacts state|preview|apply|undo\n                        Add this Mac's contacts to one assistant's OKG; JSON on stdin\n  ",
    env!("TA_BIN_NAME"),
    " okg types|list|suggest|search|neighbours|show <instance> … [--json]\n                        Read an assistant's OKG; writes nothing (`okg --help`)\n  ",
    env!("TA_BIN_NAME"),
    " plan add|edit|list|pause|resume|delete|tick|run …\n                        Schedule an instruction for an assistant (`plan --help`)\n  ",
    env!("TA_BIN_NAME"),
    " tasks lists|list-new|add|show|edit|done|reopen|cancel|share …\n                        An assistant's native task lists (`tasks --help`)\n  ",
    env!("TA_BIN_NAME"),
    " contacts ingest|list|threshold|export|import …\n                        An assistant's work and personal contact tiers (`contacts --help`)\n  ",
    env!("TA_BIN_NAME"),
    " runner run|install-agent\n                        Serve every assistant instance in one process (`runner --help`)\n  ",
    env!("TA_BIN_NAME"),
    " settings <family> get|set …\n                        The configuration the console serves as JSON (`settings --help`)\n  ",
    env!("TA_BIN_NAME"),
    " files scan|log [--assistant <id>]\n                        Record and show changes in an assistant's store (`files --help`)\n\n\
`<verb> --help` prints that verb's usage. Instances live in ~/trusty-agents/<instance>/.\n",
);

/// Launch the binary: own the tokio runtime, run [`run`] on it, and tear the
/// runtime down with a bounded wait.
///
/// Why (#3655): see [`SHUTDOWN_GRACE`].
/// What: builds a multi-thread runtime, blocks on [`run`], then calls
/// `shutdown_timeout`. `run()`'s own result is returned unchanged, except
/// that #12746 an `okg ingest` run with failed items prints its error and
/// exits with `EXIT_ITEMS_FAILED` (3) after the runtime is down, and a
/// refused `ta plan` request exits 2 (#12835).
/// Test: `tests/version_provenance.rs` drives the binary through here;
/// `failed_and_unreadable_items_are_named_and_the_run_exits_3`,
/// `an_invalid_rule_exits_2_with_a_message`.
pub fn run_to_completion() -> Result<()> {
    // #13006: `ta handoff verify` needs no runtime; its exit code and one
    // stdout line are its whole answer, so nothing else may print first.
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if is_handoff_verify(&argv) {
        std::process::exit(crate::handoff::verify_cmd::run_stdio());
    }
    // #14482: the hidden reader of one document, a child of `okg import-drive`.
    if let Some(code) = crate::okg_import::drive::child_exit(&argv) {
        std::process::exit(code);
    }
    // Db3: the isolated AWS files, pinned while the process has one thread.
    crate::aws_signin::pin_process_env();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("failed to build the tokio runtime")?;
    let result = runtime.block_on(run());

    let started = Instant::now();
    runtime.shutdown_timeout(SHUTDOWN_GRACE);
    if started.elapsed() >= SHUTDOWN_GRACE {
        tracing::warn!(
            grace_secs = SHUTDOWN_GRACE.as_secs(),
            "background tasks did not finish within the shutdown grace; exiting anyway"
        );
    }
    // #13116: a signalled ask daemon exits non-zero; its log line is written.
    if let Err(e) = &result
        && let Some(code) = e.downcast_ref::<crate::ask::daemon::DaemonExitCode>()
    {
        std::process::exit(code.0);
    }
    // #12746: a distinct status for "ran, but items failed".
    if let Err(e) = &result
        && let Some(failed) = e.downcast_ref::<crate::okg_ingest_cli::ItemsFailed>()
    {
        eprintln!("{failed}");
        std::process::exit(i32::from(crate::okg_ingest_cli::EXIT_ITEMS_FAILED));
    }
    // #12835, #13437, #13436, #14063: a refused plan, tasks, contacts or
    // settings request exits 2; the console maps it to a 4xx.
    if let Err(e) = &result
        && let Some((refused, code)) = crate::cli_verbs::refusal_exit(e)
    {
        eprintln!("Error: {refused}");
        std::process::exit(i32::from(code));
    }
    // #12797: `ta handoff --result` printed a state that holds no result.
    if let Err(e) = &result
        && let Some(missing) = e.downcast_ref::<crate::handoff::status::NoResult>()
    {
        eprintln!("Error: {missing}");
        std::process::exit(i32::from(crate::handoff::status::EXIT_NO_RESULT));
    }
    // #13648, #13604: `ta handoff --status|--result` could not read the target's
    // state.
    if let Err(e) = &result
        && let Some(unread) = e.downcast_ref::<crate::handoff::status::StateUnavailable>()
    {
        eprintln!("Error: {unread}");
        std::process::exit(i32::from(crate::handoff::status::EXIT_STATE_UNAVAILABLE));
    }
    result
}

/// Whether `argv` is exactly `<bin> handoff verify` (#13006); any further
/// word leaves it to `ta handoff`, so an instance named `verify` still works.
/// Test: `cli::tests::only_bare_handoff_verify_is_the_verify_command`.
fn is_handoff_verify(argv: &[std::ffi::OsString]) -> bool {
    matches!(argv, [_, verb, sub] if verb == "handoff" && sub == "verify")
}

/// What the binary does for one argv.
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Version,
    Help,
    Config,
    ConfigProfile,
    McpServe,
    /// #11650: `ask <instance> <question…>`.
    Ask,
    /// #11650: `ask-daemon <instance>`.
    AskDaemon,
    /// #11650: `handoff <instance> --to tm|tc …` (slice 3c).
    Handoff,
    /// #12453: `approve <instance> <key>`, an approval-gated handoff.
    Approve,
    /// #13350: `decline <instance> <key>`, the refusal of a proposed handoff.
    Decline,
    /// #11742: `list`, the instance homes.
    List,
    /// #13064: `status [--all] [<instance>]`, the running daemons' builds.
    Status,
    /// #12453: `stop <instance> [--confirm <nonce>]`.
    Stop,
    /// #12453: `agenda <instance> list|add|done …`.
    Agenda,
    /// #12453 I6: `tui [--url <server>]`, the terminal chat.
    Tui,
    /// #12453: `okg ingest <instance> …`, a model-free doc-store ingest;
    /// #14392: and the read verbs.
    Okg,
    /// #12835: `plan add|edit|list|pause|resume|delete …`.
    Plan,
    /// #13437: `tasks lists|list-new|add|show|edit|done|reopen|cancel|share …`.
    Tasks,
    /// #13436: `contacts ingest|list|threshold|export|import …`.
    Contacts,
    /// #12951: `runner run|install-agent`, the Assistant Runner.
    Runner,
    /// #14063: `settings <family> get|set …`, the console config routes.
    Settings,
    /// `files scan|log`, the assistant file store.
    Files,
    /// Db3: `aws-sign-in status|start`, the assistants' AWS sign-in.
    AwsSignIn,
    Unknown(String),
}

/// Classify argv into the one [`Command`] it asks for.
///
/// Why: a pure function, so the removal of `--api`/`--port` is testable
/// without spawning the binary.
/// What: `--version`/`-V` anywhere wins (the old startup path checked the
/// whole argv); otherwise the first argument picks the verb. No argument
/// prints help.
/// Test: `cli::tests::removed_modes_are_unknown`, `cli::tests::verbs_route`.
fn classify(args: &[String]) -> Command {
    if args.iter().skip(1).any(|a| a == "--version" || a == "-V") {
        return Command::Version;
    }
    match args.get(1).map(String::as_str) {
        None | Some("--help") | Some("-h") | Some("help") => Command::Help,
        Some("config") if args.get(2).map(String::as_str) == Some("profile") => {
            Command::ConfigProfile
        }
        Some("config") => Command::Config,
        Some("mcp-serve") => Command::McpServe,
        Some("ask") => Command::Ask,
        Some(crate::ask::daemon::DAEMON_VERB) => Command::AskDaemon,
        Some("handoff") => Command::Handoff,
        Some("approve") => Command::Approve,
        Some("decline") => Command::Decline,
        Some("list") => Command::List,
        Some("status") => Command::Status,
        Some("stop") => Command::Stop,
        Some("agenda") => Command::Agenda,
        Some("tui") => Command::Tui,
        Some("okg") => Command::Okg,
        Some("plan") => Command::Plan,
        Some("tasks") => Command::Tasks,
        Some("contacts") => Command::Contacts,
        Some("runner") => Command::Runner,
        Some("settings") => Command::Settings,
        Some("files") => Command::Files,
        Some("aws-sign-in") => Command::AwsSignIn,
        Some(other) => Command::Unknown(other.to_string()),
    }
}

/// Library entry point for the `ta` binary and its `tagent` alias.
///
/// Why: kept in the library so a downstream launcher can call
/// `install_plugins(...)` first, as before the cut.
/// What: installs the rustls crypto provider (#4825), then runs the verb
/// [`classify`] picks. An unknown argument — including the removed `--api`,
/// `--serve` and `--port` — prints the usage on stderr and fails.
/// Test: `tests/no_network_listener.rs`, `tests/help_exit_code.rs`.
pub async fn run() -> Result<()> {
    crate::tls::install_crypto_provider()?;
    let args: Vec<String> = std::env::args().collect();
    let command = classify(&args);
    // #11742: `<verb> --help` prints the verb's usage and exits 0.
    if let Some(verb) = hand_parsed_verb(&command)
        && wants_help(verb, &args[2..])
    {
        print!("{}", verb_usage(verb));
        return Ok(());
    }
    match command {
        Command::Version => {
            println!("{}", crate::build_info::version_string());
            Ok(())
        }
        Command::Help => {
            print!("{USAGE}");
            Ok(())
        }
        Command::Config => run_config_subcommand(&args[1..]).await,
        Command::ConfigProfile => run_config_profile_subcommand(&args[3..]),
        Command::McpServe => crate::mcp_serve::run_mcp_serve().await,
        Command::Ask => run_ask(&args[2..]).await,
        Command::AskDaemon => {
            let Some(id) = args.get(2) else {
                anyhow::bail!("usage: {BIN_NAME} ask-daemon <instance>");
            };
            // #13116: a signalled daemon exits non-zero so launchd restarts it.
            match crate::ask::daemon::run_daemon(id).await?.exit_code() {
                0 => Ok(()),
                code => Err(crate::ask::daemon::DaemonExitCode(code).into()),
            }
        }
        // #13006: approve and handoff errors can hold a key; escape them for display.
        Command::Handoff => crate::handoff::shown_result(run_handoff(&args[2..]).await),
        Command::Approve => crate::handoff::shown_result(run_approve(&args[2..]).await),
        Command::Decline => crate::handoff::shown_result(run_decline(&args[2..]).await),
        Command::List => run_list(),
        Command::Status => crate::cli_status::run_status(&args[2..]).await,
        Command::Stop => crate::cli_lifecycle::run_stop(&args[2..]).await,
        Command::Agenda => crate::cli_lifecycle::run_agenda(&args[2..]),
        Command::Tui => Ok(crate::tui::run(&args[2..]).await?),
        Command::Okg => crate::okg_ingest_cli::run(&args[1..]).await,
        Command::Plan => crate::plan::cli::run(&args[2..]).await,
        Command::Tasks => crate::tasks::cli::run(&args[2..]).await,
        Command::Contacts => crate::contacts::cli::run(&args[2..]).await,
        Command::Runner => crate::runner::cli(&args[2..]).await,
        Command::Settings => crate::settings::cli::run(&args[2..]).await,
        Command::Files => crate::filestore::cli::run(&args[2..]).await,
        Command::AwsSignIn => crate::aws_signin::cli::run(&args[2..]).await,
        Command::Unknown(arg) => {
            eprint!("{USAGE}");
            anyhow::bail!(
                "unknown argument `{arg}`; the HTTP API and harness modes were removed (#11632)"
            )
        }
    }
}

/// The [`Verb`] whose usage `--help` prints, for a verb `ta` parses by hand.
/// `config` verbs are clap's and print their own help.
fn hand_parsed_verb(command: &Command) -> Option<Verb> {
    match command {
        Command::Ask => Some(Verb::Ask),
        Command::AskDaemon => Some(Verb::AskDaemon),
        Command::Handoff => Some(Verb::Handoff),
        Command::Approve => Some(Verb::Approve),
        Command::Decline => Some(Verb::Decline),
        Command::List => Some(Verb::List),
        Command::Status => Some(Verb::Status),
        Command::McpServe => Some(Verb::McpServe),
        Command::Stop => Some(Verb::Stop),
        Command::Agenda => Some(Verb::Agenda),
        Command::Tui => Some(Verb::Tui),
        _ => None,
    }
}

/// `ta ask <instance> [--kind brief] <question…>`: print the instance's
/// answer (#11650).
///
/// Why: the client half of slice 3b.
/// What: [`parse_ask_args`], then the daemon is this executable
/// (`ask-daemon`), started only when none serves the instance. Every failure
/// is an error with a non-zero exit.
/// Test: `ask_starts_the_daemon_on_demand_and_it_exits_idle`,
/// `ask_names_an_unknown_instance`,
/// `help_words_inside_a_question_are_asked`,
/// `a_leading_double_dash_is_dropped_from_the_question` (`tests/ask_daemon.rs`).
async fn run_ask(rest: &[String]) -> Result<()> {
    use crate::ask::daemon::{DaemonLauncher, ask_instance};
    let (id, kind, question) = parse_ask_args(rest)?;
    // #11742: a cold start prints one progress line on stderr.
    let launcher = DaemonLauncher::current_exe()?.with_progress();
    // #12453: `ta ask` at the owner's terminal is the owner channel.
    let origin = crate::ask::AskOrigin::Cli;
    let answer = ask_instance(None, &id, &question, kind, origin, &launcher).await?;
    println!("{answer}");
    Ok(())
}

/// The instance id, kind and question of `ta ask`'s arguments.
///
/// What: `--kind <k>` (or `--kind=<k>`) is an option only as the first word
/// after the instance id, and only `brief` is accepted (#12453); then a
/// leading `--` is dropped (#11742) and the remaining words are joined into
/// the question. A `--kind` anywhere else is question text.
/// Test: `tests::ask_args_without_kind_are_a_plain_ask`,
/// `tests::ask_args_with_kind_brief_are_a_brief`,
/// `tests::an_unknown_or_missing_kind_is_a_usage_error`.
fn parse_ask_args(rest: &[String]) -> Result<(String, crate::ask::AskKind, String)> {
    let usage = || anyhow::anyhow!("usage: {BIN_NAME} ask <instance> [--kind brief] <question…>");
    let id = rest.first().ok_or_else(usage)?;
    let mut words = rest.get(1..).unwrap_or_default();
    let mut kind = crate::ask::AskKind::Ask;
    // See #12453
    let value = match words {
        [flag, value, tail @ ..] if flag == "--kind" => Some((value.as_str(), tail)),
        [flag] if flag == "--kind" => {
            anyhow::bail!("--kind needs a value; only `brief` is accepted")
        }
        [flag, tail @ ..] => flag.strip_prefix("--kind=").map(|v| (v, tail)),
        [] => None,
    };
    if let Some((value, tail)) = value {
        anyhow::ensure!(
            value == "brief",
            "unknown --kind `{value}`; only `brief` is accepted"
        );
        kind = crate::ask::AskKind::Brief;
        words = tail;
    }
    // #11742: a leading `--` ends options; the words after it are the question.
    if let [dashes, tail @ ..] = words
        && dashes == "--"
    {
        words = tail;
    }
    let question = words.join(" ");
    if question.trim().is_empty() {
        return Err(usage());
    }
    Ok((id.clone(), kind, question))
}

/// `ta handoff <instance> --to tm|tc [--key <key>] [--] <task…>` (#11650).
///
/// Why: the CLI half of slice 3c.
/// What: parses with [`crate::handoff::parse_args`], resolves the instance
/// home (an unknown instance is an error), and runs
/// [`crate::handoff::handoff`] with tm over `tm serve --stdio` and tc on the
/// shared `tcode serve` socket. Prints the report as one JSON line; every
/// failure, `outcome_unknown` included, is an error with a non-zero exit.
/// Test: `handoff_to_tm_creates_then_reuses_the_session`,
/// `handoff_to_tc_prints_the_handle_once_per_key`,
/// `handoff_without_a_target_is_refused` (`tests/handoff_cli.rs`).
async fn run_handoff(rest: &[String]) -> Result<()> {
    use crate::handoff::architect::ARCHITECT_MCP_PROGRAM;
    use crate::handoff::{Clients, StdioArchitect, StdioTm, UdsTc, handoff, parse_args};
    // #12453: `handoff <instance> --resolve <key> …` records, never dispatches.
    if let [id, flag, tail @ ..] = rest
        && flag == "--resolve"
    {
        return crate::cli_lifecycle::run_resolve(id, tail).await;
    }
    // #12797: `--status` / `--result` read the ledgers and the target only.
    if let [_, flag, ..] = rest
        && (flag == "--status" || flag == "--result")
    {
        return crate::handoff::status::run(rest).await;
    }
    // #12797: `--cancel <key>` stops a dispatched handoff at its target once.
    if let [_, flag, ..] = rest
        && flag == "--cancel"
    {
        return crate::handoff::cancel::run(rest).await;
    }
    let args = parse_args(rest)?;
    let home = crate::ask::daemon::resolve_home(None, &args.instance)?;
    let tm = StdioTm::new("tm");
    let tc = UdsTc::shared();
    // #12453 M22: never reached here; `parse_args` refuses `--to architect`.
    let architect = StdioArchitect::new(ARCHITECT_MCP_PROGRAM);
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    let report = handoff(&home, &args, clients).await?;
    // #13006: escape invisible characters in the key with JSON escapes.
    println!("{}", crate::handoff::report_json(&report)?);
    Ok(())
}

/// `ta decline <instance> <key>`: decline a proposed handoff (#13350) or,
/// #13369, a pending write action.
///
/// Why: the owner's way to refuse a proposal; before this one could only
/// approve it.
/// What: resolves the instance home and runs [`decline_routed`]; prints the
/// key and the time of the decline as one JSON line, the same for a repeated
/// decline. Every refusal or store failure is an error with a non-zero exit,
/// and nothing is declined.
/// Test: `verbs_route`, `a_declined_proposal_is_recorded_and_never_dispatches`
/// (in `handoff::tests::decline_tests`).
async fn run_decline(rest: &[String]) -> Result<()> {
    let [instance, key] = rest else {
        anyhow::bail!("usage: {BIN_NAME} decline <instance> <key>");
    };
    let home = crate::ask::daemon::resolve_home(None, instance)?;
    let report = decline_routed(&home, key).await?;
    println!("{}", crate::handoff::approvals::escaped_json(&report)?);
    Ok(())
}

/// `ta decline`'s routing: a pending write action first, then a handoff.
///
/// Why: #13369 — one `ta decline` verb for both stores, routed as
/// `ta approve` routes: by the `pa-` prefix, falling through on
/// `NotAnAction`.
/// What: [`crate::ask::tools::approved_write::decline::decline_action`];
/// when the id is not an action, [`crate::handoff::decline::decline`]. An
/// id both stores hold is refused as ambiguous.
/// Test: `crate::ask::tests::approved_write_decline_tests::ta_decline_routes_an_action_a_handoff_and_refuses_an_ambiguous_id`.
pub(crate) async fn decline_routed(
    home: &crate::assistants::AssistantHome,
    key: &str,
) -> Result<crate::handoff::decline::DeclineReport> {
    use crate::ask::tools::approved_write::decline::{ActionDecline, decline_action};
    use crate::handoff::decline::{DeclineVia, decline};
    // #13369: a `pa-` id declines in the pending-action store.
    match decline_action(home, key, DeclineVia::Cli).await? {
        ActionDecline::Declined(report) => Ok(report),
        ActionDecline::NotAnAction => Ok(decline(home, key, DeclineVia::Cli).await?),
    }
}

/// `ta approve <instance> <key> [--yes]`: review, then dispatch, a proposed
/// handoff (#12453) or, #13321, run a pending write action.
///
/// Why: M3.3 — the owner's step between an ask's `propose_handoff` and the
/// dispatch; the ask path never dispatches, and a bare approve only shows
/// the proposal.
/// What: resolves the instance home and runs
/// [`crate::handoff::approvals::approve_step`] with the same clients as
/// `ta handoff`. Without `--yes` it prints the proposal and exits 0; with it,
/// prints the report as one JSON line. Every refusal or failure is an error
/// with a non-zero exit. #13004: `--yes` first passes the presence gate —
/// Touch ID or the password on this Mac, the process's account as the
/// approver, the login Keychain key, the OS nonce source and the system
/// clock; the escaped prompt text
/// ([`crate::handoff::approval_gate::prompt_text`]) goes to stderr. Off
/// macOS, or over SSH, the gate refuses and nothing is approved. #13321: an
/// id the pending-action store holds goes to
/// [`crate::ask::tools::approved_write::approve_action_step`] behind the same gate
/// with the [`crate::ask::tools::approved_write::LiveRunner`]; any other key is a
/// handoff as before.
/// Test: `approve_without_yes_shows_the_proposal_and_dispatches_nothing`,
/// `approve_dispatches_the_proposal_once` (in `handoff::tests::approval_tests`),
/// `the_system_gate_refuses_off_macos` (in `handoff::tests::proof_tests`),
/// `verbs_route`.
async fn run_approve(rest: &[String]) -> Result<()> {
    use crate::ask::tools::approved_write::ActionStep;
    use crate::handoff::approval_gate::{KeychainKeys, PresenceGate, process_owner};
    use crate::handoff::approvals::{ApproveStep, approve_step, replayed_notice};
    use crate::handoff::architect::ARCHITECT_MCP_PROGRAM;
    use crate::handoff::proof::UrandomNonces;
    use crate::handoff::{Clients, StdioArchitect, StdioTm, UdsTc};
    let yes = rest.iter().any(|a| a == "--yes");
    let words: Vec<&String> = rest.iter().filter(|a| *a != "--yes").collect();
    let [instance, key] = words.as_slice() else {
        anyhow::bail!("usage: {BIN_NAME} approve <instance> <key> [--yes]");
    };
    let home = crate::ask::daemon::resolve_home(None, instance)?;
    let tm = StdioTm::new("tm");
    let tc = UdsTc::shared();
    // #12453 M22: the Architect's stdio MCP bridge, spawned only on a send.
    let architect = StdioArchitect::new(ARCHITECT_MCP_PROGRAM);
    let clients = Clients {
        tm: &tm,
        tc: &tc,
        architect: &architect,
    };
    // #13004: the real presence check, account, Keychain key, nonces and clock.
    let env = |name: &str| std::env::var_os(name);
    let clock = || chrono::Utc::now().timestamp();
    let show = |line: &str| eprintln!("{line}");
    let gate = PresenceGate {
        presence: &trusty_common::presence_local::LocalAuthenticator,
        owner: &process_owner,
        keys: &KeychainKeys,
        nonces: &UrandomNonces,
        env: &env,
        clock: &clock,
        show: &show,
    };
    // #13321: a pending write action id (`pa-...`) runs through its own step.
    let runner = crate::ask::tools::approved_write::LiveRunner;
    match crate::ask::tools::approved_write::approve_action_step(&home, key, yes, &gate, &runner)
        .await?
    {
        ActionStep::NotAnAction => {}
        ActionStep::Review(text) => {
            print!("{text}");
            return Ok(());
        }
        ActionStep::Ran { id, tool, result } => {
            let line = serde_json::json!({ "id": id, "tool": tool, "result": result });
            println!("{}", crate::handoff::approvals::escaped_json(&line)?);
            return Ok(());
        }
    }
    // See #12453: the user home is read once here and passed to the project check.
    let user_home = crate::handoff::isolation::user_home();
    match approve_step(&home, user_home.as_deref(), key, yes, clients, &gate).await? {
        ApproveStep::Review(text) => print!("{text}"),
        ApproveStep::Dispatched(report) => {
            if report.replayed {
                // #13006: the key is escaped before it reaches the terminal.
                eprintln!("{}", replayed_notice(key));
            }
            // #13006: escape invisible characters in the key with JSON escapes.
            println!("{}", crate::handoff::report_json(&report)?);
        }
    }
    Ok(())
}

/// Parse and run the universal `config` command (#2405) from an argv tail.
///
/// Why: mounts the one inference-provider credential CLI every primary binary
/// shares (epic #2400 Wave 1).
/// What: `argv_tail` starts at the literal `config` token (clap treats it as
/// the program name). `parse_from` renders help and errors and exits as clap
/// normally would; on success the command runs against the shared store.
/// Test: `tests/config_mount.rs` drives the built binary with `config --help`
/// and `config keys list`.
async fn run_config_subcommand(argv_tail: &[String]) -> Result<()> {
    use clap::Parser as _;

    /// Thin `Parser` wrapper so the shared `ConfigCommand` args can be parsed
    /// from an argv tail.
    #[derive(clap::Parser)]
    #[command(
        name = concat!(env!("TA_BIN_NAME"), " config"),
        about = "Manage inference provider configuration (API keys)."
    )]
    struct ConfigParser {
        #[command(flatten)]
        cmd: trusty_common::inference::config::ConfigCommand,
    }

    // #11742: clap names the program after argv[0]; make usage read `ta config`.
    let argv = std::iter::once(format!("{BIN_NAME} config")).chain(argv_tail[1..].iter().cloned());
    ConfigParser::parse_from(argv).cmd.run().await
}

/// Parse and run `ta config profile show|set` (#3406 follow-up).
///
/// Why: gives `~/.trusty-agents/user.toml` (name/email/timezone/location) a
/// CLI instead of hand-edited TOML.
/// What: `argv_tail` starts after the literal `profile` token. `show` prints
/// the profile (or "not set"); `set` overwrites only the flags passed and
/// saves.
/// Test: `tests/config_mount.rs::profile_show_then_set_round_trips`.
fn run_config_profile_subcommand(argv_tail: &[String]) -> Result<()> {
    use crate::identity::user_profile::UserProfile;
    use clap::Parser as _;

    /// `ta config profile <verb>`.
    #[derive(clap::Parser)]
    #[command(
        name = concat!(env!("TA_BIN_NAME"), " config profile"),
        about = "Manage the user profile."
    )]
    struct ProfileParser {
        #[command(subcommand)]
        verb: ProfileVerb,
    }

    #[derive(clap::Subcommand)]
    enum ProfileVerb {
        /// Print the current profile (or "not set").
        Show,
        /// Update one or more profile fields, creating the profile if absent.
        Set {
            #[arg(long)]
            name: Option<String>,
            #[arg(long)]
            email: Option<String>,
            #[arg(long)]
            timezone: Option<String>,
            #[arg(long)]
            location: Option<String>,
        },
    }

    let parsed = ProfileParser::parse_from(
        std::iter::once(format!("{BIN_NAME} config profile")).chain(argv_tail.iter().cloned()),
    );

    match parsed.verb {
        ProfileVerb::Show => match UserProfile::load() {
            Some(p) => {
                println!("name:     {}", p.name);
                println!("email:    {}", p.email.as_deref().unwrap_or("(not set)"));
                println!("timezone: {}", p.timezone.as_deref().unwrap_or("(not set)"));
                println!("location: {}", p.location.as_deref().unwrap_or("(not set)"));
                println!("saved at: {}", UserProfile::profile_path().display());
            }
            None => println!(
                "No profile set. Set TAGENT_USER_NAME/_EMAIL/_TIMEZONE/_LOCATION in \
                 the environment, or run `{BIN_NAME} config profile set --name <name>`."
            ),
        },
        ProfileVerb::Set {
            name,
            email,
            timezone,
            location,
        } => {
            let mut profile = UserProfile::load().unwrap_or_default();
            if let Some(name) = name {
                profile.name = name;
            }
            if email.is_some() {
                profile.email = email;
            }
            if timezone.is_some() {
                profile.timezone = timezone;
            }
            if location.is_some() {
                profile.location = location;
            }
            if profile.created_at.is_empty() {
                profile.created_at = chrono::Utc::now().to_rfc3339();
            }
            if !profile.is_complete() {
                anyhow::bail!("refusing to save a profile with no name — pass --name");
            }
            profile.save().context("failed to save user profile")?;
            println!(
                "Saved profile for {} to {}.",
                profile.name,
                UserProfile::profile_path().display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<String> {
        std::iter::once(BIN_NAME)
            .chain(parts.iter().copied())
            .map(String::from)
            .collect()
    }

    /// Why (#11632): the HTTP API and harness modes are gone; their flags must
    /// not fall through to anything that could start them.
    /// Test: itself.
    #[test]
    fn removed_modes_are_unknown() {
        for flag in [
            "--api",
            "--serve",
            "--port",
            "--ctrl",
            "--workflow",
            "--agent",
        ] {
            assert_eq!(
                classify(&argv(&[flag, "8080"])),
                Command::Unknown(flag.to_string()),
                "{flag}"
            );
        }
    }

    /// Why: each kept verb reaches its own handler.
    /// Test: itself.
    #[test]
    fn only_bare_handoff_verify_is_the_verify_command() {
        let os = |words: &[&str]| -> Vec<std::ffi::OsString> {
            words.iter().map(std::ffi::OsString::from).collect()
        };
        assert!(super::is_handoff_verify(&os(&["ta", "handoff", "verify"])));
        assert!(!super::is_handoff_verify(&os(&[
            "ta", "handoff", "verify", "--to", "tm", "x"
        ])));
        assert!(!super::is_handoff_verify(&os(&["ta", "handoff", "izzie"])));
        assert!(!super::is_handoff_verify(&os(&["ta", "approve", "verify"])));
    }

    #[test]
    fn verbs_route() {
        assert_eq!(classify(&argv(&[])), Command::Help);
        assert_eq!(classify(&argv(&["-h"])), Command::Help);
        assert_eq!(classify(&argv(&["mcp-serve"])), Command::McpServe);
        assert_eq!(
            classify(&argv(&["config", "keys", "list"])),
            Command::Config
        );
        assert_eq!(
            classify(&argv(&["config", "profile", "show"])),
            Command::ConfigProfile
        );
        assert_eq!(classify(&argv(&["mcp-serve", "-V"])), Command::Version);
        assert_eq!(classify(&argv(&["ask", "izzie", "hi"])), Command::Ask);
        assert_eq!(
            classify(&argv(&["tui", "--url", "http://127.0.0.1:9"])),
            Command::Tui
        );
        assert_eq!(
            classify(&argv(&["ask-daemon", "izzie"])),
            Command::AskDaemon
        );
        assert_eq!(
            classify(&argv(&["handoff", "izzie", "--to", "tm", "x"])),
            Command::Handoff
        );
        assert_eq!(classify(&argv(&["list"])), Command::List);
        assert_eq!(classify(&argv(&["status", "--all"])), Command::Status);
        assert_eq!(classify(&argv(&["stop", "izzie"])), Command::Stop);
        assert_eq!(
            classify(&argv(&["agenda", "izzie", "list"])),
            Command::Agenda
        );
        assert_eq!(
            classify(&argv(&["okg", "ingest", "assistant"])),
            Command::Okg
        );
        assert_eq!(
            classify(&argv(&["approve", "assistant", "k"])),
            Command::Approve
        );
        // #13350
        assert_eq!(
            classify(&argv(&["decline", "assistant", "k"])),
            Command::Decline
        );
        // #13436
        assert_eq!(
            classify(&argv(&["contacts", "list", "--assistant", "a"])),
            Command::Contacts
        );
    }

    /// Why (#11742): one help rule for every hand-parsed verb; `--` ends it.
    /// Test: itself.
    #[test]
    fn help_words_before_the_terminator_ask_for_help() {
        let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let help = |verb, w: &[&str]| wants_help(verb, &words(w));
        assert!(help(Verb::Ask, &["--help"]));
        assert!(help(Verb::Ask, &["-h", "x"]));
        assert!(help(Verb::Ask, &["izzie", "--help"]));
        assert!(!help(Verb::Ask, &["izzie", "--help", "do"]));
        assert!(!help(Verb::Ask, &["izzie", "what", "is", "-h"]));
        assert!(!help(Verb::Ask, &["izzie", "--", "--help"]));
        assert!(help(Verb::Handoff, &["--help"]));
        assert!(help(Verb::Handoff, &["izzie", "--to", "tm", "-h"]));
        assert!(help(Verb::Handoff, &["izzie", "--key=k", "--help"]));
        assert!(!help(Verb::Handoff, &["izzie", "--to", "tm", "do", "-h"]));
        assert!(!help(Verb::Handoff, &["izzie", "--", "-h"]));
        assert!(help(Verb::List, &["-h"]));
        assert!(!help(Verb::McpServe, &["--", "-h"]));
    }

    /// Why (#11632): the binary is `ta`, and its name comes from the
    /// manifest through `build.rs`; a wrong or empty export would rename
    /// every help line silently.
    /// Test: itself.
    #[test]
    fn bin_name_is_the_manifest_name() {
        assert_eq!(BIN_NAME, "ta");
        assert!(USAGE.starts_with("ta — Trusty Assistants"), "{USAGE}");
        assert!(!USAGE.contains("tagent"), "{USAGE}");
    }

    fn words(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| (*p).to_string()).collect()
    }

    /// #12453: without `--kind` the parse is the pre-#12453 one.
    #[test]
    fn ask_args_without_kind_are_a_plain_ask() {
        use crate::ask::AskKind::Ask;
        for (parts, question) in [
            (
                &["izzie", "what", "--kind", "brief"][..],
                "what --kind brief",
            ),
            (&["izzie", "--", "--kind", "brief", "x"], "--kind brief x"),
            (&["izzie", "--", "hi"], "hi"),
        ] {
            let parsed = parse_ask_args(&words(parts)).unwrap();
            assert_eq!(parsed, ("izzie".into(), Ask, question.into()), "{parts:?}");
        }
    }

    #[test]
    fn ask_args_with_kind_brief_are_a_brief() {
        use crate::ask::AskKind::Brief;
        for parts in [
            &["izzie", "--kind", "brief", "plan", "the", "week"][..],
            &["izzie", "--kind=brief", "plan", "the", "week"],
            &["izzie", "--kind", "brief", "--", "plan", "the", "week"],
        ] {
            let parsed = parse_ask_args(&words(parts)).unwrap();
            assert_eq!(
                parsed,
                ("izzie".into(), Brief, "plan the week".into()),
                "{parts:?}"
            );
        }
    }

    #[test]
    fn an_unknown_or_missing_kind_is_a_usage_error() {
        for (parts, says) in [
            (
                &["izzie", "--kind", "long", "hi"][..],
                "unknown --kind `long`",
            ),
            (&["izzie", "--kind=ask", "hi"], "unknown --kind `ask`"),
            (&["izzie", "--kind"], "--kind needs a value"),
            (&["izzie", "--kind", "brief"], "usage:"),
        ] {
            let err = parse_ask_args(&words(parts)).unwrap_err().to_string();
            assert!(err.contains(says), "{parts:?}: {err}");
        }
    }
}
