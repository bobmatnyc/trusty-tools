//! `tm doctor` probe: do the tmux SERVER's globals match tm's spec (#6469)?
//!
//! Why: `create_managed_session` applies `history-limit`, `mouse` and
//! `alternate-screen` before every pane tm creates, and verifies them (#3386).
//! Nothing verifies the server tm did NOT create the panes on. A tmux server
//! restart with tmux-continuum restore recreates every `tm-*` session through
//! resurrect's own bare `new-session`, so those panes bake tmux's factory
//! 2000-line `history-limit` and can enter the alternate screen — scrollback
//! collapses to one screen and nothing says so (observed on `tm-dogfood`,
//! server restart 2026-08-27). The daemon now re-asserts the globals at boot
//! reconcile; this is the probe that says whether they actually hold, for a
//! server that came up any other way.
//!
//! **A pane already created keeps the limit it was born with.** `history-limit`
//! is captured into a pane's ring buffer AT CREATION TIME, so a green row here
//! means new panes are correct, never that an existing pane was repaired. The
//! remedy this check names is therefore restarting the affected session, not
//! re-running a `set-option`.
//!
//! What: [`check_tmux_options`] reads the configured spec, probes the live
//! server, and folds the two into a [`DoctorCheck`]. [`build_tmux_options_check`]
//! is the pure decision over already-gathered values, so every branch is
//! testable without a tmux server.
//! Test: the `tests` module below.

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::core::trusty_tools_config::ResolvedTmuxOptions;

/// Stable check name.
pub(super) const CHECK_NAME: &str = "tmux_options";

/// What the live tmux server reports for each option tm specifies.
///
/// Why: each option is probed independently and any of them can fail on its
/// own (an old tmux that does not know the option, a server that went away
/// between two probes). Folding a failed probe into a default would report a
/// drift that was never observed, so "not observed" is its own value.
/// What: `None` means the probe could not read that option.
/// Test: `unreadable_options_report_unknown`, `matching_options_report_ok`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct ObservedTmuxOptions {
    /// Server-global `history-limit`, or `None` when unreadable.
    pub history_limit: Option<u32>,
    /// Server-global `mouse`, or `None` when unreadable.
    pub mouse: Option<bool>,
    /// Window-global `alternate-screen` (#5151), or `None` when unreadable.
    pub alternate_screen: Option<bool>,
}

/// Render a tmux boolean the way tmux itself does.
fn on_off(value: bool) -> &'static str {
    if value { "on" } else { "off" }
}

/// Decide the check from an already-gathered observation and the configured
/// spec.
///
/// Why: pure, so the drift/agreement/unreadable branches are testable with no
/// tmux server and no `$HOME`.
/// What: `Unknown` when no option could be read at all — nothing was learned,
/// and a clean bill of health would be a lie. `Warn` naming every option that
/// disagrees, plus the restart remedy, since an existing pane cannot be
/// repaired in place. `Ok` when every option that COULD be read agrees, naming
/// the ones that could not.
/// Test: `matching_options_report_ok`, `drifted_history_limit_warns`,
/// `unreadable_options_report_unknown`, `a_partially_readable_server_still_reports`.
pub(super) fn build_tmux_options_check(
    observed: ObservedTmuxOptions,
    expected: &ResolvedTmuxOptions,
) -> DoctorCheck {
    let mut drift: Vec<String> = Vec::new();
    let mut unread: Vec<&str> = Vec::new();

    match observed.history_limit {
        Some(got) if got != expected.history_limit => drift.push(format!(
            "history-limit is {got}, tm specifies {}",
            expected.history_limit
        )),
        Some(_) => {}
        None => unread.push("history-limit"),
    }
    match observed.mouse {
        Some(got) if got != expected.mouse => drift.push(format!(
            "mouse is {}, tm specifies {}",
            on_off(got),
            on_off(expected.mouse)
        )),
        Some(_) => {}
        None => unread.push("mouse"),
    }
    match observed.alternate_screen {
        Some(got) if got != expected.alternate_screen => drift.push(format!(
            "alternate-screen is {}, tm specifies {}",
            on_off(got),
            on_off(expected.alternate_screen)
        )),
        Some(_) => {}
        None => unread.push("alternate-screen"),
    }

    if unread.len() == 3 {
        return DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Unknown,
            "tmux server options could not be read (no tmux binary, or no server running) — \
             whether restored panes carry tm's scrollback settings is unknown",
        );
    }

    if drift.is_empty() {
        let suffix = if unread.is_empty() {
            String::new()
        } else {
            format!(" (not readable: {})", unread.join(", "))
        };
        return DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Ok,
            format!("tmux server globals match tm's spec{suffix}"),
        );
    }

    DoctorCheck::new(
        CHECK_NAME,
        CheckStatus::Warn,
        format!(
            "tmux server globals drifted from tm's spec (#6469): {}. A server tm did not start \
             — a tmux-resurrect/continuum restore, or a manual `tmux new-session` — carries none \
             of them, so restored panes sit on tmux's factory 2000-line scrollback. Restart the \
             daemon to re-assert them, then restart the affected sessions: `history-limit` is \
             captured when a pane is created and cannot be grown in place.",
            drift.join("; ")
        ),
    )
}

/// The trimmed stdout of one `show-options` on `server` (`None` is the default
/// server, #10101), or `None` when tmux failed, exited non-zero or timed out.
///
/// Why (#12689): the shared `core::tmux` probes spawn through
/// `disclaimed_output`, which has no kill, so a hung `show-options` outlived
/// the abandoned probe thread and `tm doctor` itself.
/// What: `cmd`'s argv through [`crate::core::tmux::run_tmux_argv_bounded`],
/// which kills the tmux client's process group at `budget`. The caller's
/// [`crate::core::bounded_proc::with_deadline`] shortens `budget` further and
/// refuses a spawn once it has passed.
/// Test: `run_doctor_kills_a_hung_tmux_options_probe_12689`.
fn show_option(
    bin: &str,
    server: Option<&str>,
    cmd: &crate::core::tmux::TmuxCommand,
    budget: std::time::Duration,
) -> Option<String> {
    let argv = crate::core::tmux_server::server_argv(server, crate::core::tmux::tmux_argv(cmd));
    let output = crate::core::tmux::run_tmux_argv_bounded(bin, &argv, budget).ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Map a tmux boolean the way tmux prints it. Anything else is `None`: a
/// value tmux does not document must not be guessed at, because a wrong guess
/// reports agreement that was never observed.
/// Test: `show_option_values_parse_as_tmux_prints_them`.
fn parse_on_off(raw: &str) -> Option<bool> {
    match raw {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// The three option probes against one server (#10101: `None` is the
/// default server).
///
/// What: `history-limit` and `mouse` (`show-options -g`) and the
/// window-scoped `alternate-screen` (`show-options -wg`, #5151), each through
/// [`show_option`]. #12689: all three share one deadline at `budget`, so the
/// probe thread kills its last tmux client by then and spawns none after it.
/// Test: `run_doctor_kills_a_hung_tmux_options_probe_12689`,
/// `show_option_values_parse_as_tmux_prints_them`.
fn observe_server(
    bin: &str,
    server: Option<&str>,
    budget: std::time::Duration,
) -> ObservedTmuxOptions {
    use crate::core::tmux::{
        ALTERNATE_SCREEN_OPTION, HISTORY_LIMIT_OPTION, MOUSE_OPTION, TmuxCommand,
    };
    let global = |name: &str| TmuxCommand::ShowGlobalOption {
        name: name.to_owned(),
    };
    let window = TmuxCommand::ShowWindowGlobalOption {
        name: ALTERNATE_SCREEN_OPTION.to_owned(),
    };
    let deadline = std::time::Instant::now() + budget;
    crate::core::bounded_proc::with_deadline(deadline, || ObservedTmuxOptions {
        history_limit: show_option(bin, server, &global(HISTORY_LIMIT_OPTION), budget)
            .and_then(|raw| raw.parse::<u32>().ok()),
        mouse: show_option(bin, server, &global(MOUSE_OPTION), budget)
            .as_deref()
            .and_then(parse_on_off),
        alternate_screen: show_option(bin, server, &window, budget)
            .as_deref()
            .and_then(parse_on_off),
    })
}

/// Fold one check per tmux server into the one row the doctor shows (#10101).
///
/// Why: a PM on a workspace server gets that server's globals, not the
/// default server's, so the default server's row says nothing about it.
/// What: the default server's check alone is returned unchanged, so a host
/// with no workspace server reports exactly as before. Otherwise the worst
/// status, and one `<server>: <message>` clause per server.
/// Test: `one_server_reports_unchanged`, `a_workspace_server_is_reported_by_name`.
pub(super) fn fold_server_checks(mut checks: Vec<(String, DoctorCheck)>) -> DoctorCheck {
    if checks.len() == 1 {
        return checks.remove(0).1;
    }
    let status = checks
        .iter()
        .fold(CheckStatus::Ok, |worst, (_, c)| worst.worst(c.status));
    let message = checks
        .iter()
        .map(|(server, c)| format!("{server}: {}", c.message))
        .collect::<Vec<_>>()
        .join(" | ");
    DoctorCheck::new(CHECK_NAME, status, message)
}

/// Probe each live tmux server and compare it against the configured spec.
///
/// Why: the one entry point `run_doctor` calls.
/// What: resolves the tmux binary, runs the three read-only `show-options`
/// probes on the default server and (#10101) on every live workspace server,
/// decides each with [`build_tmux_options_check`] against the `tmux:` section
/// of `TrustyToolsConfig`, and folds them with [`fold_server_checks`].
/// Read-only — it never sets an option and never starts a server, so a quiet
/// host stays quiet and reports `Unknown`.
/// Test: the decision is covered by `build_tmux_options_check`'s and
/// `fold_server_checks`'s tests; the per-server bound by
/// `a_hung_workspace_server_reads_unknown_within_the_budget`.
pub(super) fn check_tmux_options() -> DoctorCheck {
    let bin = crate::core::tmux::resolve_tmux_binary_or_bare();
    let config = crate::core::trusty_tools_config::TrustyToolsConfig::load();
    let expected = crate::core::trusty_tools_config::resolve_tmux_options(&config);
    let socket_dir = crate::core::tmux_server::ambient_socket_dir();
    tmux_options_row(
        &bin,
        &socket_dir,
        &expected,
        crate::core::tmux_server::PROBE_BUDGET,
    )
}

/// [`check_tmux_options`] over a given tmux binary, socket directory and
/// per-server probe budget (#10101).
///
/// Why: a hung workspace server would block an unbounded `show-options` and
/// with it the whole `tm doctor` run.
/// What: the default server is probed as before. Each live workspace server
/// in `socket_dir` is probed through
/// [`crate::core::tmux_server::bounded_probe`] keyed on its socket: within
/// `budget`, and not at all while an earlier probe of it is still blocked.
/// Such a server's clause is `Unknown` naming the server (#4005: a probe that
/// timed out learned nothing), so the row is never `Ok`.
/// Test: `a_hung_workspace_server_reads_unknown_within_the_budget`.
pub(super) fn tmux_options_row(
    bin: &str,
    socket_dir: &std::path::Path,
    expected: &ResolvedTmuxOptions,
    budget: std::time::Duration,
) -> DoctorCheck {
    // An unreadable socket directory adds no servers; the default row stands.
    let servers = crate::core::tmux_server::live_workspace_servers(socket_dir).unwrap_or_default();
    // #12689: the default server is bounded too, keyed on its own socket.
    let default_key = crate::core::tmux_server::server_socket_path(socket_dir, "default");
    let mut checks = vec![(
        "default server".to_owned(),
        bounded_server_check(bin, None, "default", &default_key, expected, budget),
    )];
    checks.extend(servers.into_iter().map(|server| {
        let key = crate::core::tmux_server::server_socket_path(socket_dir, &server);
        let check = bounded_server_check(bin, Some(&server), &server, &key, expected, budget);
        (server, check)
    }));
    fold_server_checks(checks)
}

/// One server's check, probed through
/// [`crate::core::tmux_server::bounded_probe`] keyed on `key` (#10101, #12689).
///
/// Why: an unbounded `show-options` against a hung server held the whole
/// `tm doctor` run; #12689 found the default server was still unbounded.
/// What: the three option probes on `server` (`None` is the default server)
/// within `budget`, and not at all while an earlier probe of `key` still
/// blocks. Then `Unknown` naming `label` (#4005: a probe that timed out
/// learned nothing), never `Ok`, even when some options were read (#13880).
/// Test: `a_hung_workspace_server_reads_unknown_within_the_budget`,
/// `a_hung_default_server_reads_unknown_within_the_budget_12689`,
/// `a_server_that_hangs_mid_probe_reads_unknown_13880`,
/// `a_probe_that_ends_in_time_keeps_its_row_13880`.
fn bounded_server_check(
    bin: &str,
    server: Option<&str>,
    label: &str,
    key: &std::path::Path,
    expected: &ResolvedTmuxOptions,
    budget: std::time::Duration,
) -> DoctorCheck {
    let (probe_bin, probe_server) = (bin.to_owned(), server.map(str::to_owned));
    let observed = crate::core::tmux_server::bounded_probe(key, budget, move || {
        // #12689: the probe thread kills its own tmux client at `budget`.
        let started = std::time::Instant::now();
        let observed = observe_server(&probe_bin, probe_server.as_deref(), budget);
        // #13880: a probe that used up its budget did not answer, whoever times out first.
        (started.elapsed() < budget).then_some(observed)
    })
    .flatten();
    match observed {
        Some(observed) => build_tmux_options_check(observed, expected),
        None => DoctorCheck::new(
            CHECK_NAME,
            CheckStatus::Unknown,
            format!(
                "tmux server '{label}' did not answer within {}s or is already being \
                 probed; its options were not checked",
                budget.as_secs_f32()
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_server_reports_unchanged() {
        let only = DoctorCheck::new(CHECK_NAME, CheckStatus::Ok, "fine");
        let folded = fold_server_checks(vec![("default server".into(), only.clone())]);
        assert_eq!(folded.message, only.message);
        assert_eq!(folded.status, only.status);
    }

    #[test]
    fn a_workspace_server_is_reported_by_name() {
        let folded = fold_server_checks(vec![
            (
                "default server".into(),
                DoctorCheck::new(CHECK_NAME, CheckStatus::Ok, "fine"),
            ),
            (
                "tm-ws-x".into(),
                DoctorCheck::new(CHECK_NAME, CheckStatus::Warn, "drifted"),
            ),
        ]);
        assert_eq!(folded.status, CheckStatus::Warn);
        assert_eq!(folded.message, "default server: fine | tm-ws-x: drifted");
    }

    /// #10101 error arm (Fail-Open Check): a live workspace server whose
    /// `show-options` hangs. The row returns within the budget, reads
    /// `Unknown` naming the server, and a second run while the first probe
    /// still blocks spawns no second tmux client. Red on ed04279554, whose
    /// unbounded probe waited out every hung call. #12689: the hung client is
    /// killed at the budget, so the server is free for the next probe.
    // #10748: the tmux spawn guard reads process-global `$HOME`, which a
    // concurrent `#[serial]` test redirects; the probe then reads refused.
    #[serial_test::serial]
    #[test]
    fn a_hung_workspace_server_reads_unknown_within_the_budget() {
        let dir = crate::test_support::hermetic_temp_dir();
        let server = "tm-ws-10101d-opts";
        // A socket that accepts a connect, so the server reads live.
        let _listener =
            std::os::unix::net::UnixListener::bind(dir.path().join(server)).expect("bind");
        let log = dir.path().join("calls.log");
        let bin = dir.path().join("fake-tmux");
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nif [ \"$1\" = -L ]; then sleep 3; fi\nexit 1\n",
            log.display()
        );
        trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
        let bin = bin.to_string_lossy().into_owned();
        let budget = std::time::Duration::from_millis(300);

        let started = std::time::Instant::now();
        let row = tmux_options_row(&bin, dir.path(), &spec(), budget);
        let took = started.elapsed();

        assert!(took < std::time::Duration::from_secs(2), "took {took:?}");
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        assert!(
            row.message
                .contains(&format!("{server}: tmux server '{server}' did not answer")),
            "{}",
            row.message
        );
        // #12689: the hung client is killed at the budget, which frees the
        // server for its next probe.
        let key = crate::core::tmux_server::server_socket_path(dir.path(), server);
        wait_until("the first probe to be killed", || {
            !crate::core::tmux_server::probe_in_flight(&key)
        });
        // #10429: a loaded host can kill the first client before its `echo`
        // runs, so count the calls from here, not from zero.
        let before = on_server_calls(&log);
        // A probe with a longer budget blocks; a run during it spawns nothing.
        let blocking = {
            let (bin, dir) = (bin.clone(), dir.path().to_path_buf());
            let long = std::time::Duration::from_secs(2);
            std::thread::spawn(move || tmux_options_row(&bin, &dir, &spec(), long))
        };
        wait_until("the blocking probe to reach the server", || {
            on_server_calls(&log) == before + 1 && crate::core::tmux_server::probe_in_flight(&key)
        });
        let again = tmux_options_row(&bin, dir.path(), &spec(), budget);
        assert_eq!(again.status, CheckStatus::Unknown, "{}", again.message);
        let blocked = blocking.join().expect("blocking probe thread");
        assert_eq!(blocked.status, CheckStatus::Unknown, "{}", blocked.message);
        let calls = std::fs::read_to_string(&log).expect("log");
        assert_eq!(
            on_server_calls(&log),
            before + 1,
            "the hung server was probed while a probe blocked: {calls}"
        );
    }

    /// How many tmux calls in `log` named a workspace server (`-L`).
    fn on_server_calls(log: &std::path::Path) -> usize {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter(|l| l.starts_with("-L "))
            .count()
    }

    /// Poll `done` every 10 ms; panic naming `what` after 5 s.
    fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
        let started = std::time::Instant::now();
        while !done() {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(5),
                "timed out waiting for {what}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// #12689: tmux prints `on`/`off` for a boolean; anything else is unread.
    #[test]
    fn show_option_values_parse_as_tmux_prints_them() {
        assert_eq!(parse_on_off("on"), Some(true));
        assert_eq!(parse_on_off("off"), Some(false));
        assert_eq!(parse_on_off("yes"), None);
        assert_eq!(parse_on_off(""), None);
    }

    /// #12689 regression (Fail-Open Check): a DEFAULT server whose
    /// `show-options` hangs as well. The row still returns within the budget
    /// and reads `Unknown` naming the default server. Red on c6b22b6f02, where
    /// only the workspace probe was bounded.
    // #10748: `$HOME` as the test above.
    #[serial_test::serial]
    #[test]
    fn a_hung_default_server_reads_unknown_within_the_budget_12689() {
        let dir = crate::test_support::hermetic_temp_dir();
        let server = "tm-ws-12689-opts";
        let _listener =
            std::os::unix::net::UnixListener::bind(dir.path().join(server)).expect("bind");
        let bin = dir.path().join("fake-tmux");
        let script = "#!/bin/sh\n[ -n \"$TM_12689_WARM\" ] && exit 0\nexec sleep 5\n";
        trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
        // A warm stub: the first exec of a new script can stall on its own.
        let warmed = std::process::Command::new(&bin)
            .env("TM_12689_WARM", "1")
            .status()
            .expect("warm the stub");
        assert!(warmed.success(), "{warmed:?}");
        let bin = bin.to_string_lossy().into_owned();
        let budget = std::time::Duration::from_millis(300);

        let started = std::time::Instant::now();
        let row = tmux_options_row(&bin, dir.path(), &spec(), budget);
        let took = started.elapsed();

        assert!(took < std::time::Duration::from_secs(2), "took {took:?}");
        assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
        assert!(
            row.message
                .contains("default server: tmux server 'default' did not answer"),
            "{}",
            row.message
        );
    }

    /// The default server's row for a fake tmux running `body`, its probe
    /// always ending before the caller's timer (#13880).
    fn row_when_the_probe_ends_first(body: &str, budget: std::time::Duration) -> DoctorCheck {
        let dir = crate::test_support::hermetic_temp_dir();
        let bin = dir.path().join("fake-tmux");
        let script = format!("#!/bin/sh\n[ -n \"$TM_13880_WARM\" ] && exit 0\n{body}\n");
        trusty_common::exec_stub::write_executable(&bin, script).expect("fake tmux");
        // A warm stub: the first exec of a new script can stall on its own.
        let warmed = std::process::Command::new(&bin)
            .env("TM_13880_WARM", "1")
            .status()
            .expect("warm the stub");
        assert!(warmed.success(), "{warmed:?}");
        let bin = bin.to_string_lossy().into_owned();
        crate::core::tmux_server::with_probe_ending_first(|| {
            tmux_options_row(&bin, dir.path(), &spec(), budget)
        })
    }

    /// #13880 regression (Fail-Open Check): a server that hangs at any of the
    /// three options, its probe ending before the caller's timer, reads
    /// `Unknown` as not answering. Red on 78084f4c05, which read `Ok` once one
    /// option had been answered.
    // #10748: `$HOME` as the tests above.
    #[serial_test::serial]
    #[test]
    fn a_server_that_hangs_mid_probe_reads_unknown_13880() {
        let budget = std::time::Duration::from_secs(1);
        for body in [
            "case \"$*\" in *history-limit*) echo 100000; exit 0 ;; esac\nexec sleep 30",
            "case \"$*\" in *history-limit*) echo 100000; exit 0 ;; *mouse*) echo on; exit 0 ;; \
             esac\nexec sleep 30",
            "exec sleep 30",
        ] {
            let row = row_when_the_probe_ends_first(body, budget);
            assert_eq!(row.status, CheckStatus::Unknown, "{body}: {}", row.message);
            assert!(
                row.message.contains("tmux server 'default' did not answer"),
                "{body}: {}",
                row.message
            );
        }
    }

    /// #13880: a probe that ends within its budget keeps the row it earned: a
    /// server that answers, no server running, and no tmux binary.
    // #10748: `$HOME` as the tests above.
    #[serial_test::serial]
    #[test]
    fn a_probe_that_ends_in_time_keeps_its_row_13880() {
        let budget = std::time::Duration::from_secs(30);
        let answers = "case \"$*\" in *history-limit*) echo 100000 ;; *mouse*) echo on ;; \
                       *alternate-screen*) echo off ;; esac";
        let row = row_when_the_probe_ends_first(answers, budget);
        assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);

        let dir = crate::test_support::hermetic_temp_dir();
        let missing = dir.path().join("no-tmux").to_string_lossy().into_owned();
        for row in [
            row_when_the_probe_ends_first("exit 1", budget),
            tmux_options_row(&missing, dir.path(), &spec(), budget),
        ] {
            assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
            assert!(
                row.message.contains("no tmux binary, or no server running"),
                "{}",
                row.message
            );
        }
    }

    /// The spec these tests compare against — tm's shipped defaults.
    fn spec() -> ResolvedTmuxOptions {
        ResolvedTmuxOptions {
            history_limit: 100_000,
            mouse: true,
            alternate_screen: false,
        }
    }

    #[test]
    fn matching_options_report_ok() {
        let check = build_tmux_options_check(
            ObservedTmuxOptions {
                history_limit: Some(100_000),
                mouse: Some(true),
                alternate_screen: Some(false),
            },
            &spec(),
        );
        assert_eq!(check.status, CheckStatus::Ok);
    }

    /// The #6469 signature: a restored server on tmux's factory 2000.
    #[test]
    fn drifted_history_limit_warns() {
        let check = build_tmux_options_check(
            ObservedTmuxOptions {
                history_limit: Some(2000),
                mouse: Some(true),
                alternate_screen: Some(false),
            },
            &spec(),
        );
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(
            check.message.contains("history-limit is 2000"),
            "{}",
            check.message
        );
        assert!(check.message.contains("100000"), "{}", check.message);
    }

    /// alternate-screen ON is the other half of the restore signature: the
    /// pane leaves no scrollback behind at all.
    #[test]
    fn drifted_alternate_screen_warns() {
        let check = build_tmux_options_check(
            ObservedTmuxOptions {
                history_limit: Some(100_000),
                mouse: Some(true),
                alternate_screen: Some(true),
            },
            &spec(),
        );
        assert_eq!(check.status, CheckStatus::Warn);
        assert!(
            check.message.contains("alternate-screen is on"),
            "{}",
            check.message
        );
    }

    /// No tmux, or no server: nothing was learned, so the row must not read as
    /// a clean bill of health.
    #[test]
    fn unreadable_options_report_unknown() {
        let check = build_tmux_options_check(ObservedTmuxOptions::default(), &spec());
        assert_eq!(check.status, CheckStatus::Unknown);
    }

    /// A server that answers some probes and not others still reports on the
    /// ones it answered, naming the rest.
    #[test]
    fn a_partially_readable_server_still_reports() {
        let check = build_tmux_options_check(
            ObservedTmuxOptions {
                history_limit: Some(100_000),
                mouse: None,
                alternate_screen: None,
            },
            &spec(),
        );
        assert_eq!(check.status, CheckStatus::Ok);
        assert!(check.message.contains("mouse"), "{}", check.message);
        assert!(
            check.message.contains("alternate-screen"),
            "{}",
            check.message
        );
    }
}
