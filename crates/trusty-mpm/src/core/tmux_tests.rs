//! Unit tests for trusty-mpm's tmux adapter (#2398/#3386/#5151), split out
//! of `tmux.rs` to keep that file under the 500-SLOC production cap (#610) —
//! the inline `mod tests` counted as production source.
//!
//! Every process-spawning test drives a scripted fake `tmux` binary written
//! to a temp dir, so none of them needs a live tmux server.

use super::*;

// ── #8233: the pane COMMAND-line length guard ──

#[test]
fn pane_command_limit_sits_below_max_canon() {
    // The tty's canonical-mode buffer is MAX_CANON = 1024 bytes on macOS
    // (`sys/syslimits.h:89`; `fpathconf(pty, _PC_MAX_CANON)` agrees). The guard
    // must sit below it with room for the terminating newline, and must not be
    // so low that the fixed-shape launch line (< 512 bytes) cannot pass.
    const {
        assert!(MAX_PANE_COMMAND_BYTES < 1024);
        assert!(MAX_PANE_COMMAND_BYTES >= 512);
    }
}

#[test]
fn oversized_pane_command_is_refused() {
    // The failure this exists for: 1054 bytes typed, ~1020 delivered, the rest
    // dropped by the kernel with nothing able to notice.
    let line = "x".repeat(MAX_PANE_COMMAND_BYTES + 1);
    let msg = refuse_oversized_pane_command(&line).expect("an over-length line must be refused");
    assert!(msg.contains("MAX_CANON"), "{msg}");
    assert!(
        msg.contains(&(MAX_PANE_COMMAND_BYTES + 1).to_string()),
        "{msg}"
    );
}

#[test]
fn pane_command_at_the_limit_is_allowed() {
    let line = "x".repeat(MAX_PANE_COMMAND_BYTES);
    assert!(refuse_oversized_pane_command(&line).is_none());
}

#[test]
fn send_command_line_refuses_an_oversized_line() {
    // Nothing is typed and nothing is spawned: the refusal happens before any
    // tmux process starts, so a bogus binary path proves no exec occurred.
    let line = "x".repeat(MAX_PANE_COMMAND_BYTES + 1);
    let err = send_command_line(
        Some("/nonexistent/definitely-not-tmux"),
        None,
        &TmuxTarget::session("tm-sess"),
        &line,
    )
    .expect_err("an over-length command must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
    assert!(err.to_string().contains("#8233"), "{err}");
}

// ── #8308: the CLI/client launch lines go through the same guard ──

/// A fake `tmux` that appends each invocation's argv to `<dir>/argv.log`.
fn argv_logging_tmux(dir: &std::path::Path, exit: u8) -> (String, std::path::PathBuf) {
    let log = dir.join("argv.log");
    let script = format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\necho 'fake failure' >&2\nexit {exit}\n",
        log.display()
    );
    (write_fake_tmux(dir, "fake-tmux-argv", &script), log)
}

#[serial_test::serial]
#[test]
fn launch_line_over_the_limit_is_refused_before_tmux_runs() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = argv_logging_tmux(dir.path(), 0);
    let line = "x".repeat(MAX_PANE_COMMAND_BYTES + 1);
    let err = send_launch_line(Some(&bin), None, "tm-sess", &line)
        .expect_err("an over-length launch line must be refused");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput, "{err}");
    assert!(!log.exists(), "tmux must not run for a refused line");
}

#[serial_test::serial]
#[test]
fn launch_line_within_the_limit_reaches_tmux() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = argv_logging_tmux(dir.path(), 0);
    send_launch_line(Some(&bin), None, "tm-sess", "echo short-line")
        .expect("a short line is typed");
    let argv = std::fs::read_to_string(&log).unwrap();
    assert!(argv.contains("-l echo short-line"), "{argv}");
    assert!(argv.contains("Enter"), "{argv}");

    // A non-zero `send-keys` exit is an error that carries tmux's stderr.
    let failing = tempfile::tempdir().unwrap();
    let (bin, _) = argv_logging_tmux(failing.path(), 1);
    let err =
        send_launch_line(Some(&bin), None, "tm-sess", "echo").expect_err("exit 1 is a failure");
    assert!(err.to_string().contains("fake failure"), "{err}");
}

/// #10101: a launch line for a PM on its workspace server is typed on that
/// server, every `send-keys` behind its `-L`.
#[serial_test::serial]
#[test]
fn a_launch_line_for_a_named_server_is_typed_there() {
    let dir = tempfile::tempdir().unwrap();
    let (bin, log) = argv_logging_tmux(dir.path(), 0);
    send_launch_line(Some(&bin), Some("tm-ws-proj-abc"), "tm-sess", "echo hi")
        .expect("a short line is typed");
    let argv = std::fs::read_to_string(&log).unwrap();
    assert_eq!(argv.lines().count(), 2, "{argv}");
    assert!(
        argv.lines()
            .all(|l| l.starts_with("-L tm-ws-proj-abc send-keys")),
        "{argv}"
    );
}

/// #8308: no launch site types its `claude` line through the unguarded free
/// [`send_line`]; each goes through `cli_launch::send_spec_launch`, which types
/// through [`send_launch_line`].
///
/// Why: the sites take no tmux seam, so the wiring is pinned on their source.
/// A fixed file list missed the Architect launch in `fleet/launch.rs`, so the
/// check sweeps every tree instead.
/// What: walks every `.rs` under `src/` (`bin/`, `client/` and the rest) except
/// `core/tmux.rs`, which defines the function, and this file. It fails on a
/// call of the free `send_line(` and on a `use` of `core::tmux` that names it;
/// a `.send_line(` driver method and a `fn send_line(` definition are other
/// functions. The per-file counts stop a moved call from passing vacuously.
#[test]
fn cli_launch_paths_type_through_the_guard() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offenders = Vec::new();
    for entry in walkdir::WalkDir::new(root.join("src")) {
        let entry = entry.unwrap();
        let rel = entry.path().strip_prefix(root).unwrap().to_string_lossy();
        if !rel.ends_with(".rs") || rel == "src/core/tmux.rs" || rel == "src/core/tmux_tests.rs" {
            continue;
        }
        let src = std::fs::read_to_string(entry.path()).unwrap();
        offenders.extend(
            unguarded_send_lines(&src)
                .iter()
                .map(|n| format!("{rel}:{n}")),
        );
    }
    assert!(
        offenders.is_empty(),
        "launch line typed through the unguarded core::tmux::send_line: {offenders:?}"
    );
    // #8308: the six sites start `claude` through the launch-spec helper, and
    // the helper is the one caller of the guarded send.
    // #11270: the CLI sites reach it through `LaunchHost::start_claude`.
    let spec_send = "cli_launch::send_spec_launch_at(";
    for (file, needle, sites) in [
        ("src/bin/tm/commands/launch.rs", "host.start_claude(", 2),
        (
            "src/bin/tm/commands/session/start.rs",
            "host.start_claude(",
            1,
        ),
        ("src/bin/tm/commands/launch_host.rs", spec_send, 1),
        ("src/client/http_client/session_connect.rs", spec_send, 1),
        // #8878: the fleet path binds itself, so it sends unbound.
        (
            "src/bin/tm/commands/fleet/launch.rs",
            "cli_launch::send_spec_launch_unbound(",
            1,
        ),
        ("src/runtime/cli_launch.rs", "tmux::send_launch_line(", 1),
    ] {
        let src = std::fs::read_to_string(root.join(file)).unwrap();
        assert_eq!(
            src.matches(needle).count(),
            sites,
            "{file}: expected {sites} `{needle}` site(s)"
        );
    }
}

/// The sweep's matcher flags a qualified or imported call and the import, and
/// nothing that is a different function (#8308).
#[test]
fn unguarded_send_lines_flags_calls_and_imports_only() {
    for (src, want) in [
        ("let s = tmux::send_line(None, &t, &cmd)?;", vec![1]),
        (
            "use trusty_mpm::core::tmux::{self, send_line};\nsend_line(None, &t, c);",
            vec![1, 2],
        ),
        (
            "use crate::core::tmux::{\n    TmuxTarget,\n    send_line,\n};",
            vec![1],
        ),
        (
            "driver.send_line(&t, x)?;\n    .send_line(&t, x)\nfn send_line(&self) {}",
            vec![],
        ),
        (
            "tmux::send_launch_line(None, s, c)?;\nx.send_line_to_pane(n, p, t);",
            vec![],
        ),
        (
            "// tmux::send_line(None, &t, c)\nuse crate::core::tmux::TmuxTarget;",
            vec![],
        ),
    ] {
        assert_eq!(unguarded_send_lines(src), want, "{src}");
    }
}

/// 1-based lines in `src` that call, or import, the free `core::tmux::send_line`.
fn unguarded_send_lines(src: &str) -> Vec<usize> {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    let mut hits = Vec::new();
    let mut open_use: Option<(usize, String)> = None;
    for (i, line) in src.lines().enumerate() {
        let code = line.trim_start();
        if code.starts_with("//") {
            continue;
        }
        for (at, _) in code.match_indices("send_line(") {
            let before = &code[..at];
            // A driver method, a definition, or a longer identifier.
            let other =
                before.ends_with('.') || before.ends_with("fn ") || before.ends_with(is_ident);
            if !other {
                hits.push(i + 1);
            }
        }
        let bare = code
            .strip_prefix("pub(crate) ")
            .or_else(|| code.strip_prefix("pub "));
        if open_use.is_none() && bare.unwrap_or(code).starts_with("use ") {
            open_use = Some((i + 1, String::new()));
        }
        let Some((start, stmt)) = open_use.as_mut() else {
            continue;
        };
        stmt.push_str(code);
        if code.contains(';') {
            if stmt.contains("tmux") && stmt.split(|c| !is_ident(c)).any(|w| w == "send_line") {
                hits.push(*start);
            }
            open_use = None;
        }
    }
    hits
}

// ── #2414: untyped-argv builders for display-message / show-environment ──

#[test]
fn display_message_argv_untargeted() {
    assert_eq!(
        display_message_argv(None, "#S"),
        vec!["display-message", "-p", "#S"]
    );
}

#[test]
fn display_message_argv_session_targeted() {
    assert_eq!(
        display_message_argv(Some(&TmuxTarget::session("tmpm-sess")), "#{pane_pid}"),
        vec!["display-message", "-t", "=tmpm-sess:", "-p", "#{pane_pid}"]
    );
}

#[test]
fn show_environment_argv_untargeted() {
    assert_eq!(
        show_environment_argv(None, "TM_MANAGED_SESSION_ID"),
        vec!["show-environment", "TM_MANAGED_SESSION_ID"]
    );
}

#[test]
fn show_environment_argv_session_targeted() {
    assert_eq!(
        show_environment_argv(Some("tmpm-sess"), "TM_MANAGED_SESSION_ID"),
        vec![
            "show-environment",
            "-t",
            "=tmpm-sess",
            "TM_MANAGED_SESSION_ID"
        ]
    );
}

#[serial_test::serial]
#[test]
fn run_tmux_argv_with_bin_does_not_panic_on_missing_binary() {
    // Mirrors `run_tmux_with_bin_does_not_panic_on_missing_binary` for the
    // untyped-argv spawn path.
    let result = run_tmux_argv_with_bin(
        "definitely-not-a-real-tmux-binary-2414",
        &[
            "display-message".to_string(),
            "-p".to_string(),
            "#S".to_string(),
        ],
    );
    assert!(result.is_err());
}

#[test]
fn resolve_tmux_binary_does_not_panic() {
    // Works whether or not tmux is installed on the test host.
    let _ = resolve_tmux_binary();
}

/// #6542: the override reaches every resolution inside the scoped future, and
/// no resolution outside it — concurrent tests must keep the real binary.
#[tokio::test]
async fn with_tmux_binary_scopes_the_override_to_its_future() {
    let shim = std::path::PathBuf::from("/nonexistent/tmux-shim-6542");
    let (inner, inner_bare, spawned) = with_tmux_binary(shim.clone(), async {
        tokio::task::yield_now().await;
        let spawned = tokio::spawn(async { resolve_tmux_binary() })
            .await
            .expect("spawned task");
        (
            resolve_tmux_binary(),
            resolve_tmux_binary_or_bare(),
            spawned,
        )
    })
    .await;
    assert_eq!(inner, Some(shim.clone()));
    assert_eq!(inner_bare, shim.to_string_lossy());
    assert_ne!(
        spawned,
        Some(shim.clone()),
        "another task must not inherit the override"
    );
    assert_ne!(resolve_tmux_binary(), Some(shim), "the scope must end");
}

#[test]
fn resolve_tmux_binary_or_bare_never_empty() {
    // Even when resolution fails entirely, the bare "tmux" fallback keeps
    // this non-empty — callers always get a spawnable binary name.
    assert!(!resolve_tmux_binary_or_bare().is_empty());
}

#[serial_test::serial]
#[test]
fn run_tmux_with_bin_does_not_panic_on_missing_binary() {
    // A deliberately bogus binary name must surface as an Err, never panic.
    let result = run_tmux_with_bin(
        "definitely-not-a-real-tmux-binary-2398",
        &TmuxCommand::ListSessions,
    );
    assert!(result.is_err());
}

#[serial_test::serial]
#[test]
fn create_managed_session_does_not_panic_on_missing_binary() {
    // Same smoke guarantee for the session-creation choke point: a bogus
    // binary must degrade to an Err (from the final new-session spawn),
    // never panic — including through the best-effort scrollback loop.
    let result = create_managed_session(
        Some("definitely-not-a-real-tmux-binary-2398"),
        "tmpm-test-2398-no-bin",
        None,
    );
    assert!(result.is_err());
}

#[test]
fn managed_session_command_sequence_matches_shared_layer() {
    // #3004 integration assertion: this crate's config-resolved
    // sequence must be EXACTLY what `trusty_common::tmux` would build
    // for `idempotent: true, command: None` (trusty-mpm's creation
    // semantics) with the same parameters — proving trusty-mpm's
    // session creation genuinely routes through the shared layer
    // rather than a local re-implementation drifting from it.
    let got = managed_session_command_sequence(
        "tmpm-sess",
        Some("/tmp/proj"),
        100_000,
        true,
        false,
        true,
    );
    let want = trusty_common::tmux::managed_session_commands(
        "tmpm-sess",
        Some("/tmp/proj"),
        100_000,
        true,
        false,
        true,
        None,
    );
    assert_eq!(got, want);
}

/// #3707: the exclusive create must not render `-A`, because `-A` is exactly
/// what turns a lost create race into two records sharing one pane.
#[test]
fn exclusive_command_sequence_omits_the_attach_flag() {
    let cmds =
        managed_session_command_sequence("tm-sess", Some("/tmp/p"), 100_000, true, false, false);
    let TmuxCommand::NewSession { idempotent, .. } = cmds.last().expect("ends with new-session")
    else {
        panic!("the sequence must end with NewSession");
    };
    assert!(!idempotent, "the exclusive create must not pass -A");
    let argv = trusty_common::tmux::tmux_argv(cmds.last().expect("ends with new-session"));
    assert!(
        !argv.contains(&"-A".to_string()),
        "argv still carries -A: {argv:?}"
    );
}

#[test]
fn managed_session_command_sequence_applies_options_before_new_session() {
    let cmds = managed_session_command_sequence("tmpm-sess", None, 50_000, false, false, true);
    assert_eq!(cmds.len(), 4);
    assert!(matches!(cmds[0], TmuxCommand::SetGlobalOption { .. }));
    assert!(matches!(cmds[1], TmuxCommand::SetGlobalOption { .. }));
    // #5151: the alternate-screen entry rides the same pre-new-session
    // path, at the WINDOW scope.
    assert!(matches!(cmds[2], TmuxCommand::SetWindowGlobalOption { .. }));
    assert!(matches!(cmds[3], TmuxCommand::NewSession { .. }));
}

// ── #3386: server-up confirmed before any `set-option -g` ───────────
//
// All of these drive a scripted fake `tmux` binary (a `#!/bin/sh` script
// written to a temp dir) rather than a live tmux server, so they are
// deterministic and safe to run anywhere `sh` exists.

/// Write an executable shell script at `dir/name` with body `body`,
/// returning its path as a `String` suitable for `create_managed_session`
/// / `run_tmux_with_bin`'s `bin` parameter.
///
/// #5391, #10248: the shared writer has a child write the script, so no
/// thread of this process ever holds a writable fd a sibling test's fork
/// could inherit, and the exec cannot fail with ETXTBSY.
fn write_fake_tmux(dir: &std::path::Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    // See #10248
    trusty_common::exec_stub::write_executable(&path, body).expect("write fake tmux script");
    path.to_string_lossy().into_owned()
}

#[serial_test::serial]
#[test]
fn ensure_server_up_retries_then_succeeds() {
    // Fails the first two `start-server` invocations (simulating the
    // #3386 window right after a dead server's socket dir is torn down),
    // then succeeds on the third — exactly `START_SERVER_MAX_ATTEMPTS`.
    let dir = tempfile::tempdir().unwrap();
    let counter = dir.path().join("attempts");
    std::fs::write(&counter, "0").unwrap();
    let script = format!(
        "#!/bin/sh\nn=$(cat '{counter}')\nn=$((n + 1))\necho \"$n\" > '{counter}'\nif [ \"$n\" -lt 3 ]; then\n  echo 'error connecting to socket (No such file or directory)' >&2\n  exit 1\nfi\nexit 0\n",
        counter = counter.display()
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-retry", &script);

    let result = ensure_server_up(&bin, None);

    assert!(
        result.is_ok(),
        "must eventually succeed within {START_SERVER_MAX_ATTEMPTS} attempts: {result:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().trim(),
        "3",
        "must have retried exactly up to the succeeding attempt"
    );
}

#[serial_test::serial]
#[test]
fn ensure_server_up_fails_loudly_after_exhausting_retries() {
    // Always fails — the probe must return a loud Err after exhausting
    // every attempt rather than silently reporting success.
    let dir = tempfile::tempdir().unwrap();
    let script =
        "#!/bin/sh\necho 'error connecting to socket (No such file or directory)' >&2\nexit 1\n";
    let bin = write_fake_tmux(dir.path(), "fake-tmux-always-fails", script);

    let result = ensure_server_up(&bin, None);

    assert!(
        result.is_err(),
        "an always-failing server probe must error loudly, never proceed as if it succeeded"
    );
    assert!(
        result.unwrap_err().contains("error connecting to socket"),
        "the Err must carry the underlying failure reason"
    );
}

#[serial_test::serial]
#[test]
fn probe_history_limit_reads_back_configured_value() {
    let dir = tempfile::tempdir().unwrap();
    let script = "#!/bin/sh\necho 100000\nexit 0\n";
    let bin = write_fake_tmux(dir.path(), "fake-tmux-show-options", script);

    assert_eq!(probe_history_limit(&bin, None), Ok(100_000));
}

#[serial_test::serial]
#[test]
fn probe_history_limit_errors_on_unparsable_output() {
    let dir = tempfile::tempdir().unwrap();
    let script = "#!/bin/sh\necho 'not-a-number'\nexit 0\n";
    let bin = write_fake_tmux(dir.path(), "fake-tmux-bad-output", script);

    let result = probe_history_limit(&bin, None);
    assert!(
        result.is_err(),
        "unparsable show-options output must error loudly, not silently pass verification"
    );
}

#[serial_test::serial]
#[test]
fn probe_history_limit_errors_on_nonzero_exit() {
    let dir = tempfile::tempdir().unwrap();
    let script = "#!/bin/sh\necho 'no server running' >&2\nexit 1\n";
    let bin = write_fake_tmux(dir.path(), "fake-tmux-show-options-fails", script);

    assert!(probe_history_limit(&bin, None).is_err());
}

// ── #5151: alternate-screen probe ───────────────────────────────────

/// A `show-options)` case body for a fake tmux that answers each probe
/// by OPTION NAME (`$4`), so the `history-limit` and `alternate-screen`
/// probes can be given different answers — the whole point of #5151 is
/// that they are separate options in separate scopes.
fn fake_show_options_case(history_limit: &str, alternate_screen: &str) -> String {
    format!(
        "  show-options)\n    case \"$4\" in\n      history-limit) echo {history_limit} ;;\n      alternate-screen) echo {alternate_screen} ;;\n    esac\n    ;;\n"
    )
}

#[serial_test::serial]
#[test]
fn probe_alternate_screen_reads_back_on() {
    let dir = tempfile::tempdir().unwrap();
    let bin = write_fake_tmux(
        dir.path(),
        "fake-tmux-alt-on",
        "#!/bin/sh\necho on\nexit 0\n",
    );
    assert_eq!(probe_alternate_screen(&bin, None), Ok(true));
}

#[serial_test::serial]
#[test]
fn probe_alternate_screen_reads_back_off() {
    let dir = tempfile::tempdir().unwrap();
    let bin = write_fake_tmux(
        dir.path(),
        "fake-tmux-alt-off",
        "#!/bin/sh\necho off\nexit 0\n",
    );
    assert_eq!(probe_alternate_screen(&bin, None), Ok(false));
}

#[serial_test::serial]
#[test]
fn probe_alternate_screen_errors_on_unrecognised_value() {
    // Anything tmux does not document must NOT be guessed at — a wrong
    // guess here is a silent pass on an option that did not land.
    let dir = tempfile::tempdir().unwrap();
    let bin = write_fake_tmux(
        dir.path(),
        "fake-tmux-alt-garbage",
        "#!/bin/sh\necho maybe\nexit 0\n",
    );
    assert!(probe_alternate_screen(&bin, None).is_err());
}

#[serial_test::serial]
#[test]
fn probe_alternate_screen_errors_on_nonzero_exit() {
    let dir = tempfile::tempdir().unwrap();
    let bin = write_fake_tmux(
        dir.path(),
        "fake-tmux-alt-fails",
        "#!/bin/sh\necho 'no server running' >&2\nexit 1\n",
    );
    assert!(probe_alternate_screen(&bin, None).is_err());
}

#[serial_test::serial]
#[test]
fn probe_alternate_screen_queries_the_window_scope() {
    // #5151 fail-open guard: the probe must read `-wg`, the same scope
    // `scrollback_option_commands` writes. Measured against live tmux
    // 3.6b, `set-option -pg alternate-screen off` exits 0, a `-pg`
    // readback reports "off", and the pane STILL enters the alternate
    // screen — a probe on any other scope would confirm nothing.
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> '{log}'\necho off\nexit 0\n",
        log = log.display()
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-alt-argv", &script);

    assert_eq!(probe_alternate_screen(&bin, None), Ok(false));
    assert_eq!(
        std::fs::read_to_string(&log).unwrap().trim(),
        "show-options -wg -v alternate-screen"
    );
}

#[serial_test::serial]
#[test]
fn create_managed_session_confirms_server_before_applying_options() {
    // #3386 end-to-end (still no live tmux), revised for #9461: a fake `tmux`
    // that logs each invocation's whole argv, always succeeds, and echoes back
    // the CONFIGURED values for `show-options`. The FIRST invocation must carry
    // every `set-option` before `new-session`, `;`-joined, so the server that
    // `new-session` starts is the one the options land on. This is the choke
    // point the resume-after-server-death path routes through.
    //
    // #5040: the options are CONSTRUCTED here and injected, not resolved from
    // `~/.trusty-mpm/config.toml` on both sides, so a concurrently-running test
    // that redirects `$HOME` cannot answer the two reads differently.
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("calls.log");
    let opts = crate::core::trusty_tools_config::ResolvedTmuxOptions {
        history_limit: 123_456,
        mouse: true,
        alternate_screen: false,
    };
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> '{log}'\ncase \"$1\" in\n{show_options}esac\nexit 0\n",
        log = log.display(),
        show_options = fake_show_options_case(
            &opts.history_limit.to_string(),
            if opts.alternate_screen { "on" } else { "off" },
        )
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-order", &script);

    let outcome =
        create_managed_session_with_options(Some(&bin), "tmpm-3386-order-test", None, opts)
            .expect("fake tmux always exits 0");

    assert!(
        outcome.options_verified,
        "a fake tmux that echoes back the configured values must verify successfully"
    );
    let calls = std::fs::read_to_string(&log).unwrap();
    let first = calls.lines().next().expect("tmux was invoked");
    let words: Vec<&str> = first.split_whitespace().collect();
    let new_session = words
        .iter()
        .position(|w| *w == "new-session")
        .unwrap_or_else(|| panic!("the first invocation must create the session: {calls}"));
    let sets: Vec<usize> = words
        .iter()
        .enumerate()
        .filter(|(_, w)| **w == "set-option")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        sets.len(),
        3,
        "all three options, in one invocation: {first}"
    );
    assert!(
        sets.iter().all(|&p| p < new_session),
        "every set-option must precede new-session (#2398 ordering): {first}"
    );
    assert_eq!(
        words.iter().filter(|w| **w == ";").count(),
        3,
        "the commands must be `;`-separated: {first}"
    );
}

// ── #9461: a fresh server keeps the options only if a session holds it ──

/// A fake `tmux` that models the server lifetime the #9461 log shows.
///
/// Why: tmux's `exit-empty` default stops a server the moment its last client
/// leaves while it holds no session. `start-server` therefore starts a server
/// that is gone before the next invocation, and a following `set-option -g`
/// answers "no server running". A fake that always exits 0 cannot see that.
/// What: one invocation may carry several commands split by a `;` argument, as
/// real tmux does. A server exists while `<dir>/sessions` exists, or for one
/// invocation that carries `new-session` or `start-server`. With no server, the
/// invocation fails "no server running". `set-option` appends `name=value` to
/// `<dir>/options`; `show-options` reads it back (tmux defaults otherwise);
/// `new-session` creates `<dir>/sessions` and records the history-limit the
/// pane was born with in `<dir>/pane-history`. When the invocation ends with no
/// session, the options are dropped, as the server that held them exits.
/// `extra_case` is spliced into the per-command `case` so a test can make one
/// command fail; a failure skips the rest of the invocation, as tmux skips the
/// rest of a command list after an error. Every command name is appended to
/// `<dir>/calls`.
fn server_model_tmux(dir: &std::path::Path, name: &str, extra_case: &str) -> String {
    let d = dir.display();
    let script = format!(
        r#"#!/bin/sh
D='{d}'
starts=0
for a in "$@"; do
  case "$a" in new-session|start-server) starts=1 ;; esac
done
if [ ! -f "$D/sessions" ] && [ "$starts" -eq 0 ]; then
  echo "no server running on $D/default" >&2
  exit 1
fi
status=0
while [ "$#" -gt 0 ]; do
  cmd=$1; shift
  prev=""; last=""; all=""
  while [ "$#" -gt 0 ] && [ "$1" != ";" ]; do
    prev=$last; last=$1; all="$all $1"; shift
  done
  [ "$#" -gt 0 ] && shift
  echo "$cmd" >> "$D/calls"
  case "$cmd" in
{extra_case}    set-option) echo "$prev=$last" >> "$D/options" ;;
    show-options)
      v=$(grep "^$last=" "$D/options" 2>/dev/null | tail -n 1 | cut -d= -f2)
      if [ -z "$v" ]; then
        case "$last" in history-limit) v=2000 ;; alternate-screen) v=on ;; *) v=off ;; esac
      fi
      echo "$v" ;;
    new-session)
      h=$(grep '^history-limit=' "$D/options" 2>/dev/null | tail -n 1 | cut -d= -f2)
      echo "${{h:-2000}}" > "$D/pane-history"
      touch "$D/sessions" ;;
  esac
  [ "$status" -eq 0 ] || break
done
[ -f "$D/sessions" ] || rm -f "$D/options"
exit "$status"
"#
    );
    write_fake_tmux(dir, name, &script)
}

/// The tm-specified options #9461's doctor row compares against.
fn spec_9461() -> crate::core::trusty_tools_config::ResolvedTmuxOptions {
    crate::core::trusty_tools_config::ResolvedTmuxOptions {
        history_limit: 10_000,
        mouse: true,
        alternate_screen: false,
    }
}

/// Why (#9461): on a fresh server `start-server` exits before the separate
/// `set-option -g` calls run, so all three attempts failed "no server running",
/// the pane was born at the factory 2000 lines, and mouse stayed off.
/// What: drives the real create path against [`server_model_tmux`] with no
/// server up, then asserts the pane carries the configured history-limit, the
/// options are still on the server afterwards (what the doctor row reads), and
/// the outcome reports them verified.
/// Test: this test.
#[serial_test::serial]
#[test]
fn a_fresh_server_gets_the_options_before_the_first_pane() {
    let dir = tempfile::tempdir().unwrap();
    let bin = server_model_tmux(dir.path(), "fake-tmux-9461-fresh", "");

    let outcome =
        create_managed_session_with_options(Some(&bin), "tm-9461-fresh", None, spec_9461())
            .expect("the fake tmux spawns");

    assert!(outcome.output.status.success(), "{outcome:?}");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("pane-history"))
            .unwrap()
            .trim(),
        "10000",
        "the first pane on a fresh server must be born with the configured history-limit"
    );
    assert_eq!(probe_history_limit(&bin, None), Ok(10_000));
    assert_eq!(probe_alternate_screen(&bin, None), Ok(false));
    assert!(
        outcome.options_verified,
        "options that landed on the fresh server must report verified"
    );
}

/// Why (#9461 fail-open check): a `set-option` tmux rejects ends the command
/// list, so the chained `new-session` never runs. The pane must still be
/// created, and the outcome must not claim the options landed before it.
/// What: the alternate-screen `set-option` fails only in the chained call (a
/// call that also names `new-session`); the later re-apply succeeds, so only
/// the "applied before the pane" half can make the outcome unverified.
/// Test: this test.
#[serial_test::serial]
#[test]
fn a_failed_option_still_creates_the_pane_unverified() {
    let dir = tempfile::tempdir().unwrap();
    let reject = "    set-option)\n      if [ \"$starts\" -eq 1 ] && [ \"$prev\" = alternate-screen ]; then\n        echo 'invalid option: alternate-screen' >&2; status=1\n      else\n        echo \"$prev=$last\" >> \"$D/options\"\n      fi ;;\n";
    let bin = server_model_tmux(dir.path(), "fake-tmux-9461-reject", reject);

    let outcome =
        create_managed_session_with_options(Some(&bin), "tm-9461-reject", None, spec_9461())
            .expect("the fake tmux spawns");

    assert!(
        outcome.output.status.success(),
        "the pane must still be created: {outcome:?}"
    );
    assert!(dir.path().join("sessions").exists());
    assert!(
        !outcome.options_verified,
        "a chain that failed before new-session must never report verified"
    );
    // The re-apply after creation still repairs the server globals.
    assert_eq!(probe_history_limit(&bin, None), Ok(10_000));
}

/// Why (#9461): a `new-session` tmux refuses (the #3707 exclusive create on a
/// taken name) must reach the caller as that refusal, unverified, with no
/// options probe run against a session that is not this caller's.
/// Test: this test.
#[serial_test::serial]
#[test]
fn a_refused_new_session_is_returned_unverified() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("sessions"), "").unwrap();
    let refuse = "    new-session) echo 'duplicate session: tm-9461-dup' >&2; status=1 ;;\n";
    let bin = server_model_tmux(dir.path(), "fake-tmux-9461-dup", refuse);

    let outcome = create_managed_session_exclusive(Some(&bin), "tm-9461-dup", None)
        .expect("the fake tmux spawns");

    assert!(!outcome.output.status.success());
    assert!(String::from_utf8_lossy(&outcome.output.stderr).contains("duplicate session"));
    assert!(!outcome.options_verified);
    let calls = std::fs::read_to_string(dir.path().join("calls")).unwrap();
    assert!(
        !calls.contains("show-options"),
        "no probe may run after a refused create: {calls}"
    );
}

// ── #3386 review: apply-and-verify retries the WHOLE cycle ──────────

#[serial_test::serial]
#[test]
fn apply_and_verify_scrollback_options_succeeds_on_second_attempt() {
    // The probe reports the WRONG value on the first cycle, then the
    // correct value from the second cycle onward — the whole
    // apply-and-verify cycle (not just start-server) must retry and
    // eventually confirm success.
    let dir = tempfile::tempdir().unwrap();
    let counter = dir.path().join("probe-attempts");
    std::fs::write(&counter, "0").unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  show-options)\n    case \"$4\" in\n      history-limit)\n        n=$(cat '{counter}')\n        n=$((n + 1))\n        echo \"$n\" > '{counter}'\n        if [ \"$n\" -lt 2 ]; then\n          echo 2000\n        else\n          echo 100000\n        fi\n        ;;\n      alternate-screen) echo on ;;\n    esac\n    ;;\nesac\nexit 0\n",
        counter = counter.display()
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-verify-retry", &script);
    let options = trusty_common::tmux::scrollback_option_commands(100_000, true, true);

    let verified = apply_and_verify_scrollback_options(&bin, None, &options, 100_000, true);

    assert!(
        verified,
        "must succeed once the probe reports the expected value on a later attempt"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().trim(),
        "2",
        "must have retried the WHOLE cycle (not just start-server) exactly once"
    );
}

#[serial_test::serial]
#[test]
fn apply_and_verify_scrollback_options_returns_false_after_exhausting_retries() {
    // The probe ALWAYS reports the wrong value — every apply-and-verify
    // cycle must be attempted (never silently assumed to have worked),
    // and the function must return `false` (the caller-visible degraded
    // signal) rather than `true` once every attempt is exhausted.
    let dir = tempfile::tempdir().unwrap();
    let counter = dir.path().join("probe-attempts");
    std::fs::write(&counter, "0").unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  show-options)\n    case \"$4\" in\n      history-limit)\n        n=$(cat '{counter}')\n        n=$((n + 1))\n        echo \"$n\" > '{counter}'\n        echo 2000\n        ;;\n      alternate-screen) echo on ;;\n    esac\n    ;;\nesac\nexit 0\n",
        counter = counter.display()
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-verify-always-wrong", &script);
    let options = trusty_common::tmux::scrollback_option_commands(100_000, true, true);

    let verified = apply_and_verify_scrollback_options(&bin, None, &options, 100_000, true);

    assert!(
        !verified,
        "must return false (never silently proceed as verified) once every \
         apply-and-verify attempt is exhausted — this is the #3386 review's caller-visible \
         degraded signal"
    );
    assert_eq!(
        std::fs::read_to_string(&counter).unwrap().trim(),
        APPLY_VERIFY_MAX_ATTEMPTS.to_string(),
        "must have made exactly APPLY_VERIFY_MAX_ATTEMPTS probe attempts"
    );
}

// ── #5151: alternate-screen rides the same verified path ────────────

#[serial_test::serial]
#[test]
fn apply_and_verify_scrollback_options_fails_when_only_alternate_screen_is_wrong() {
    // #5151 regression: history-limit reads back correctly, but the
    // server reports `alternate-screen on` when `off` was configured —
    // exactly the shape a wrong-scope `set-option` produces. Verification
    // must fail. Before alternate-screen was probed at all this returned
    // `true`, reporting an ergonomics set that never landed.
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n{show_options}esac\nexit 0\n",
        show_options = fake_show_options_case("100000", "on")
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-alt-mismatch", &script);
    let options = trusty_common::tmux::scrollback_option_commands(100_000, true, false);

    let verified = apply_and_verify_scrollback_options(&bin, None, &options, 100_000, false);

    assert!(
        !verified,
        "a correct history-limit must not verify away a wrong alternate-screen — that is \
         the fail-open #5151 exists to close"
    );
}

#[serial_test::serial]
#[test]
fn apply_and_verify_scrollback_options_verifies_alternate_screen_off() {
    // The positive counterpart: when the server DOES report the
    // configured `off`, the cycle verifies on its first attempt.
    let dir = tempfile::tempdir().unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n{show_options}esac\nexit 0\n",
        show_options = fake_show_options_case("100000", "off")
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-alt-match", &script);
    let options = trusty_common::tmux::scrollback_option_commands(100_000, true, false);

    assert!(apply_and_verify_scrollback_options(
        &bin, None, &options, 100_000, false
    ));
}

#[serial_test::serial]
#[test]
fn apply_and_verify_probes_the_same_scope_it_sets() {
    // #5151 fail-open guard, asserted on the real argv the apply-and-
    // verify cycle emits: the `alternate-screen` set and its readback
    // must carry the SAME scope flag. A set at one scope verified by a
    // probe at another reports success for an option that did nothing.
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("argv.log");
    let script = format!(
        "#!/bin/sh\necho \"$@\" >> '{log}'\ncase \"$1\" in\n{show_options}esac\nexit 0\n",
        log = log.display(),
        show_options = fake_show_options_case("100000", "off")
    );
    let bin = write_fake_tmux(dir.path(), "fake-tmux-scope-log", &script);
    let options = trusty_common::tmux::scrollback_option_commands(100_000, true, false);

    assert!(apply_and_verify_scrollback_options(
        &bin, None, &options, 100_000, false
    ));

    let calls = std::fs::read_to_string(&log).unwrap();
    let scope_of = |prefix: &str| -> String {
        let line = calls
            .lines()
            .find(|l| l.starts_with(prefix) && l.contains("alternate-screen"))
            .unwrap_or_else(|| panic!("no {prefix} call for alternate-screen in: {calls}"));
        line.split_whitespace()
            .nth(1)
            .expect("scope flag")
            .to_string()
    };

    let set_scope = scope_of("set-option");
    let show_scope = scope_of("show-options");
    assert_eq!(set_scope, "-wg", "alternate-screen must be set at -wg");
    assert_eq!(
        show_scope, set_scope,
        "the readback must query the scope the set wrote: {calls}"
    );
}

// ── #6529: the tmux client's UTF-8 declaration decides whether tmux keeps
// the delimiters in a `-F` listing ────────────────────────────────────────

/// tmux reads ONE locale variable, by precedence — mirror that, not any-of.
///
/// Why: `LC_ALL=C` beside `LANG=en_US.UTF-8` is the case an any-of test gets
/// backwards. tmux takes the first non-empty of `LC_ALL`, `LC_CTYPE`, `LANG`
/// and tests only that one, so that environment is NOT UTF-8 to tmux and its
/// server sanitizes the tabs out of the reply.
/// What: pins each precedence step and the empty-value skip.
/// Test: this is the test.
#[test]
fn env_declares_utf8_follows_tmux_precedence() {
    assert!(declares_utf8(Some("en_US.UTF-8"), None, None));
    assert!(declares_utf8(Some("C.utf8"), None, None));
    assert!(!declares_utf8(Some("C"), None, None));
    assert!(!declares_utf8(Some("POSIX"), None, Some("en_US.UTF-8")));
    // An empty value is skipped, exactly as tmux's `*s == '\0'` test does.
    assert!(declares_utf8(Some(""), None, Some("en_US.UTF-8")));
    assert!(declares_utf8(None, Some("en_US.UTF-8"), Some("C")));
    // Nothing set at all — the environment launchd hands the daemon (#6529).
    assert!(!declares_utf8(None, None, None));
}

/// The helper injects `LC_ALL` only when the inherited environment needs it.
///
/// Why: overriding an operator's own UTF-8 locale is a behaviour change this
/// fix does not need. The injection exists for an environment that declares
/// nothing, which is what launchd hands the daemon.
/// What: builds a `Command` under this process's real environment and asserts
/// the helper's decision agrees with [`declares_utf8`] for that environment,
/// mutating no process-global state.
/// Test: this is the test.
#[test]
fn force_utf8_client_env_is_a_no_op_under_a_utf8_locale() {
    let read = |key: &str| std::env::var(key).ok();
    let already = declares_utf8(
        read("LC_ALL").as_deref(),
        read("LC_CTYPE").as_deref(),
        read("LANG").as_deref(),
    );
    let mut cmd = std::process::Command::new("true");
    force_utf8_client_env(&mut cmd);
    let injected = cmd
        .get_envs()
        .any(|(k, v)| k == "LC_ALL" && v == Some(std::ffi::OsStr::new(UTF8_LOCALE)));
    assert_eq!(
        injected, !already,
        "LC_ALL must be injected exactly when the environment does not already \
         declare UTF-8 (#6529)"
    );
}

/// tmux expands formats in a start directory and takes a `;` at its end as a
/// command separator, so the folder tm judged is sent in the form that tmux
/// reads back unchanged.
#[test]
fn bare_shape_checked_start_directory_is_literal_for_tmux() {
    for (dir, sent) in [
        ("/p/plain", "/p/plain"),
        ("/p/x#{l:y}", "/p/x##{l:y}"),
        ("/p/x##{l:y}/C#", "/p/x####{l:y}/C##"),
        ("/p/#[a/#S", "/p/#[a/##S"),
        ("/p/data;", r"/p/data\;"),
        (r"/p/data\;", r"/p/data\\;"),
    ] {
        let cmds = managed_session_command_sequence("s", Some(dir), 1_000, true, false, true);
        let Some(TmuxCommand::NewSession { workdir, .. }) = cmds.last() else {
            panic!("the sequence must end with NewSession");
        };
        assert_eq!(workdir.as_deref(), Some(sent));
    }
}
