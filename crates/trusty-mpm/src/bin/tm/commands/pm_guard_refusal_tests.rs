//! Fail-open regression tests for `pm_guard_refusal` (#10600, #10641).

use std::sync::{Arc, mpsc};

use serde_json::json;

use super::*;
use crate::commands::pm_guard_recovery::{FailMode, RECOVERY_NOTE};

/// The reason of a deny object, or a panic naming what it was.
fn deny_reason(response: Option<Value>) -> String {
    let response = response.expect("a failed guard must produce a deny, not an allow");
    assert_eq!(response["hookSpecificOutput"]["permissionDecision"], "deny");
    response["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// A guard body that panics, typed as the guard's own future output.
async fn panicking_guard() -> anyhow::Result<()> {
    panic!("injected guard panic (#10600 test)")
}

fn write_call() -> Value {
    json!({ "session_id": "s-1", "cwd": "/repo", "tool_name": "Write",
            "tool_input": { "file_path": "/repo/a.md", "content": "x" } })
}

fn doctor_call() -> Value {
    json!({ "session_id": "s-1", "cwd": "/repo", "tool_name": "Bash",
            "tool_input": { "command": "tm doctor" } })
}

#[tokio::test]
async fn a_panicking_guard_denies() {
    let reason = deny_reason(
        fail_closed(
            panicking_guard(),
            FailMode::Closed,
            || false,
            || Some(write_call()),
        )
        .await,
    );
    assert!(reason.starts_with("tm pm-guard: "), "{reason}");
    assert!(
        reason.contains("panicked") && reason.contains("#10600"),
        "{reason}"
    );
    assert!(reason.contains(RECOVERY_NOTE), "{reason}");
    assert!(
        reason.ends_with(&guard_policy::GUARD_FAILURE.tag()),
        "{reason}"
    );
    // A payload the guard never read gets no allowlist.
    assert!(
        fail_closed(panicking_guard(), FailMode::Closed, || false, || None)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn an_erroring_guard_denies() {
    let failing = async { Err(anyhow::anyhow!("config unreadable")) };
    let reason =
        deny_reason(fail_closed(failing, FailMode::Closed, || false, || Some(write_call())).await);
    assert!(reason.contains("config unreadable"), "{reason}");
    assert!(reason.contains("[policy GP-003 guard-failure;"), "{reason}");
}

#[tokio::test]
async fn a_failing_guard_allows_a_recovery_command() {
    // #10641: the failure refuses writes, never the repair.
    assert_eq!(
        fail_closed(
            panicking_guard(),
            FailMode::Closed,
            || false,
            || Some(doctor_call())
        )
        .await,
        None
    );
    let failing = async { Err(anyhow::anyhow!("x")) };
    assert_eq!(
        fail_closed(failing, FailMode::Closed, || false, || Some(doctor_call())).await,
        None
    );
}

#[tokio::test]
async fn a_completed_guard_keeps_its_own_answer() {
    // An allow prints nothing; a printed deny stands. Neither gets a second object.
    assert_eq!(
        fail_closed(async { Ok(()) }, FailMode::Closed, || false, || None).await,
        None
    );
    assert_eq!(
        fail_closed(async { Ok(()) }, FailMode::Closed, || true, || None).await,
        None
    );
}

#[tokio::test]
async fn emit_marks_the_decision_so_a_later_panic_prints_nothing() {
    // The critic's wiring check: `emit` goes through the process-wide
    // decision, and the wrapper reads that decision before it denies.
    emit("{\"test\":\"emit_marks_the_decision\"}");
    assert!(DECISION.is_decided(), "emit records the printed decision");
    let late = fail_closed(
        panicking_guard(),
        FailMode::Closed,
        || DECISION.is_decided(),
        || Some(write_call()),
    );
    assert_eq!(late.await, None, "stdout carries exactly one object");
    // The same holds for a local decision printed into a buffer.
    let local = Decision::new();
    assert!(local.print_once(&mut Vec::new(), &"first"));
    assert!(!local.print_once(&mut Vec::new(), &"second"));
    assert!(!local.claim());
}

/// A cloneable in-memory stdout for the watchdog.
#[derive(Clone, Default)]
struct SharedOut(Arc<Mutex<Vec<u8>>>);

impl Write for SharedOut {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl SharedOut {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(PoisonError::into_inner)).into_owned()
    }
}

/// The clock of a guard that reads no text.
fn idle_clock() -> &'static TextClock {
    Box::leak(Box::new(TextClock::new()))
}

/// What the watchdog prints for a write by `command` when `guard` runs past
/// the deadline on a thread of its own.
fn at_the_deadline(
    mode: FailMode,
    command: &str,
    guard: impl FnOnce(&'static TextClock) + Send + 'static,
) -> String {
    let decision: &'static Decision = Box::leak(Box::new(Decision::new()));
    let clock = idle_clock();
    let payload = json!({ "session_id": "s-1", "cwd": "/repo", "tool_name": "Bash",
                          "tool_input": { "command": command } });
    let out = SharedOut::default();
    let (tx, rx) = mpsc::channel();
    let expire = move || {
        let _ = tx.send(());
    };
    let wait = std::time::Duration::from_secs(1);
    spawn_watchdog(
        decision,
        wait,
        clock,
        mode,
        || Some(payload),
        out.clone(),
        expire,
    );
    std::thread::spawn(move || guard(clock));
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .expect("the watchdog fired");
    assert!(decision.is_decided());
    out.text()
}

/// A stand-in for a read that outlasts the deadline.
fn outlast() {
    std::thread::sleep(std::time::Duration::from_secs(3));
}

/// Past the deadline in the text: refused in a PM's, an agent's and the
/// Architect's session, with what to do next; the recovery commands still run.
#[test]
fn time_spent_reading_the_text_refuses_in_every_session() {
    for mode in [FailMode::Open, FailMode::Closed] {
        let text = at_the_deadline(mode, "echo a", |clock| clock.reading(outlast));
        assert!(
            text.contains("\"permissionDecision\":\"deny\""),
            "{mode:?}: a text timeout must refuse, got {text:?}"
        );
        assert!(text.contains("ran out of time"), "{text}");
        assert!(text.contains("Run it again, or split it"), "{text}");
        assert!(text.contains("[policy GP-004 "), "{text}");
        let repair = at_the_deadline(mode, "tm doctor", |clock| clock.reading(outlast));
        assert_eq!(repair, "", "{mode:?}");
    }
}

/// What the watchdog of a PM or agent session prints for `command` when the
/// process stops at the first step of `read` and goes on after the deadline.
///
/// The deadline counts from the stop, so the answer depends only on where the
/// stop falls, not on how fast the host is.
fn paused_past_the_deadline(command: &str, read: fn(&str)) -> String {
    paused_in(command, &read).expect("`read` took no step")
}

/// [`paused_past_the_deadline`] for any `read`; `None` when it took no step.
fn paused_in(command: &str, read: &dyn Fn(&str)) -> Option<String> {
    use crate::commands::pm_guard_text_clock::tests::{pause_at_next_step, this_thread};

    let decision: &'static Decision = Box::leak(Box::new(Decision::new()));
    let payload = json!({ "session_id": "s-1", "cwd": "/repo", "tool_name": "Bash",
                          "tool_input": { "command": command } });
    let out = SharedOut::default();
    let printed = out.clone();
    let (tx, rx) = mpsc::channel();
    let clock = this_thread();
    pause_at_next_step(move || {
        let wait = std::time::Duration::from_millis(50);
        let expire = move || {
            let _ = tx.send(());
        };
        spawn_watchdog(
            decision,
            wait,
            clock,
            FailMode::Open,
            || Some(payload),
            out,
            expire,
        );
        rx.recv().expect("the watchdog fired");
    });
    read(command);
    // A pause left armed fires at a later step; the next call arms its own.
    decision.is_decided().then(|| printed.text())
}

/// A write to a protected file in a long command is refused when the host
/// stops the process until the deadline while a rule reads the text, whether
/// the write comes before the long part or after it. The command is judged
/// only, never run.
#[test]
fn a_protected_write_paused_in_its_text_is_refused() {
    use crate::commands::pm_guard_bash::{evaluate_architect_pane, split_heredoc_bodies};
    use crate::commands::pm_guard_text_clock::tests::NoPanes;

    let write = "echo x > ~/.trusty-mpm/config.toml\n"; // path-literal: allow (guard input)
    let newlines = "\n".repeat(200);
    let heredocs = "a <<E\nx\nE\n".repeat(20);
    let tmux: fn(&str) = |command| drop(evaluate_architect_pane(command, &NoPanes));
    let bodies: fn(&str) = |command| drop(split_heredoc_bodies(command));
    let allowed: Vec<&str> = [
        ("newlines, write", format!("a {newlines}{write}"), tmux),
        ("write, newlines", format!("{write}{newlines}"), tmux),
        (
            "here-documents, write",
            format!("{heredocs}{write}"),
            bodies,
        ),
        (
            "write, here-documents",
            format!("{write}{heredocs}"),
            bodies,
        ),
    ]
    .into_iter()
    .filter(|(_, command, read)| {
        let text = paused_past_the_deadline(command, *read);
        let refused = text.contains("\"permissionDecision\":\"deny\"");
        assert_eq!(refused, text.contains("ran out of time"), "{text}");
        assert_eq!(refused, text.contains("[policy GP-004 "), "{text}");
        !refused
    })
    .map(|(name, ..)| name)
    .collect();
    assert!(allowed.is_empty(), "allowed: {allowed:?}");
}

/// #13887, #13861: the same pause at the first step of any rule that reads
/// the command's text refuses, whichever rule runs and wherever the write is.
#[test]
fn a_protected_write_paused_in_any_rule_is_refused_13887() {
    use crate::commands::pm_guard_text_clock::tests::{Rules, long_commands};

    let rules = Rules::new();
    let mut allowed = Vec::new();
    for (name, rule) in rules.each() {
        for (at, command) in long_commands().iter().enumerate() {
            let Some(text) = paused_in(command, &*rule) else {
                continue;
            };
            let refused = text.contains("\"permissionDecision\":\"deny\"");
            assert_eq!(refused, text.contains("ran out of time"), "{text}");
            assert_eq!(refused, text.contains("[policy GP-004 "), "{text}");
            if !refused {
                allowed.push(format!("{name}: command {at}"));
            }
        }
    }
    assert!(allowed.is_empty(), "allowed: {allowed:#?}");
}

/// #13887: a deadline in the write boundary's text work on a target (the
/// path parsing between its disk reads) refuses a PM's or agent's source
/// write into a main checkout; that work ran inside a disk-read island before.
#[test]
fn a_protected_write_paused_in_its_placing_is_refused_13887() {
    use crate::commands::pm_guard_write_boundary::evaluate_main_checkout_write;

    let checkout = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(checkout.path().join(".git")).expect("mkdir .git");
    let cwd = checkout.path().to_path_buf();
    let target = cwd.join("crates/a/src/lib.rs").display().to_string();
    let judge = move |path: &str| {
        let input = json!({ "file_path": path, "content": "fn main() {}" });
        evaluate_main_checkout_write("Write", Some(&input), &cwd)
    };
    assert!(judge(&target).is_some(), "the write is a protected one");
    let text = paused_in(&target, &|path: &str| drop(judge(path)))
        .expect("the target's text work takes a step");
    assert!(text.contains("\"permissionDecision\":\"deny\""), "{text}");
    assert!(text.contains("ran out of time"), "{text}");
    assert!(text.contains("[policy GP-004 "), "{text}");
}

/// #13861: a payload that arrives late on stdin, by a slow read or a pause of
/// the process during it, leaves its text less than the limit. A deadline in
/// that text refuses a PM's or agent's protected write. The deadline falls at
/// the text's first step, so the answer does not depend on how fast the host
/// is once the payload is in.
#[test]
fn a_late_payload_paused_in_its_text_is_refused_13861() {
    use crate::commands::pm_guard_bash::evaluate_architect_pane;
    use crate::commands::pm_guard_text_clock::tests::{NoPanes, pause_at_next_step, this_thread};

    let wait = Duration::from_secs(2);
    let command = format!("a {}echo x > ~/.trusty-mpm/config.toml\n", "\n".repeat(200)); // path-literal: allow (guard input)
    let payload = json!({ "session_id": "s-1", "cwd": "/repo", "tool_name": "Bash",
                          "tool_input": { "command": command } });
    let decision: &'static Decision = Box::leak(Box::new(Decision::new()));
    let out = SharedOut::default();
    let printed = out.clone();
    let (tx, rx) = mpsc::channel();
    let guard = std::thread::spawn(move || {
        let (clock, start) = (this_thread(), std::time::Instant::now());
        let expire = move || {
            let _ = tx.send(());
        };
        let payload = move || Some(payload);
        spawn_watchdog(decision, wait, clock, FailMode::Open, payload, out, expire);
        // The stdin read, or a pause during it, takes three fifths of the limit.
        while start.elapsed() < wait * 3 / 5 {
            std::thread::sleep(Duration::from_millis(10));
        }
        clock.payload_arrived();
        pause_at_next_step(move || rx.recv().expect("the watchdog fired"));
        drop(evaluate_architect_pane(&command, &NoPanes));
    });
    guard.join().expect("the guard ran");
    assert!(decision.is_decided());
    let text = printed.text();
    assert!(text.contains("\"permissionDecision\":\"deny\""), "{text:?}");
    assert!(text.contains("ran out of time"), "{text}");
    assert!(text.contains("[policy GP-004 "), "{text}");
}

/// Past the deadline in a disk, daemon or process read: a PM or agent call
/// runs and the Architect's is refused under GP-049, as before. So too when
/// text was read before it, or is read in the last moment after it.
#[test]
fn time_spent_outside_the_text_keeps_the_answer() {
    type Guard = fn(&'static TextClock);
    let guards: [(&str, Guard); 3] = [
        ("read only", |_| outlast()),
        ("text, then read", |clock| {
            clock.reading(|| std::thread::sleep(std::time::Duration::from_millis(600)));
            outlast();
        }),
        ("read, then text", |clock| {
            std::thread::sleep(std::time::Duration::from_millis(900));
            clock.reading(outlast);
        }),
    ];
    for (name, guard) in guards {
        let open = at_the_deadline(FailMode::Open, "echo a", guard);
        assert_eq!(open, "", "{name}: a PM or agent call runs");
        let closed = at_the_deadline(FailMode::Closed, "echo a", guard);
        assert!(closed.contains("before its deadline"), "{name}: {closed}");
        assert!(
            closed.contains(&guard_policy::GUARD_TIMEOUT.tag()),
            "{name}"
        );
    }
}

/// #13887: a hung disk, daemon or process read inside a rule's text stretch
/// keeps the deadline's other answer, after any amount of text before it.
#[test]
fn a_hung_read_inside_a_rule_keeps_the_answer_13887() {
    let guard = |clock: &'static TextClock| {
        clock.reading(|| {
            std::thread::sleep(std::time::Duration::from_millis(600));
            clock.outside(outlast);
        });
    };
    assert_eq!(at_the_deadline(FailMode::Open, "echo a", guard), "");
    let closed = at_the_deadline(FailMode::Closed, "echo a", guard);
    assert!(closed.contains("before its deadline"), "{closed}");
    assert!(
        closed.contains(&guard_policy::GUARD_TIMEOUT.tag()),
        "{closed}"
    );
}

/// #13887: an `Edit` of a `[stale_copy]` artifact whose file read stalls
/// past the deadline keeps the deadline's other answer: that read is a disk
/// read, not text. The artifact is a FIFO, so each read waits for a writer;
/// the freshness check gets one at once, the edit's read only after the
/// deadline.
#[cfg(unix)]
#[test]
fn an_edit_stalled_on_the_disk_keeps_the_answer_13887() {
    use crate::commands::pm_guard_stale_copy::evaluate_with;
    use crate::commands::pm_guard_text_clock::{reading, tests::this_thread};
    use trusty_mpm::core::stale_copy::{ObservedStore, StaleCopyConfig, StaleCopyLists};

    for mode in [FailMode::Open, FailMode::Closed] {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical tempdir");
        let doc = root.join("doc.md");
        nix::unistd::mkfifo(&doc, nix::sys::stat::Mode::S_IRWXU).expect("mkfifo");
        let lists = StaleCopyLists {
            paths: vec!["doc.md".into()],
            locked: Vec::new(),
        };
        let cfg = StaleCopyConfig::new(&root, &lists).expect("cfg");
        let store = ObservedStore::at(root.join(".trusty-mpm/stale-copy"));
        store.record(&doc, b"old").expect("the read version");
        let (release, released) = mpsc::channel::<()>();
        let fifo = doc.clone();
        let writer = std::thread::spawn(move || {
            std::fs::write(&fifo, "old").expect("the freshness read");
            released.recv().expect("released");
            std::fs::write(&fifo, "old").expect("the edit's read");
        });
        let input = json!({ "file_path": doc.display().to_string(),
                            "old_string": "old", "new_string": "new" });
        let payload = json!({ "session_id": "s-1", "cwd": root.display().to_string(),
                              "tool_name": "Edit", "tool_input": input.clone() });
        let decision: &'static Decision = Box::leak(Box::new(Decision::new()));
        let out = SharedOut::default();
        let printed = out.clone();
        let (tx, rx) = mpsc::channel();
        let guard = std::thread::spawn(move || {
            let expire = move || {
                let _ = tx.send(());
            };
            let wait = Duration::from_secs(1);
            spawn_watchdog(
                decision,
                wait,
                this_thread(),
                mode,
                move || Some(payload),
                out,
                expire,
            );
            reading(|| evaluate_with(&cfg, &store, "Edit", Some(&input), &root)).map(|d| d.reason)
        });
        rx.recv_timeout(Duration::from_secs(10))
            .expect("the watchdog fired");
        release.send(()).expect("release the writer");
        writer.join().expect("writer");
        assert_eq!(guard.join().expect("guard"), None, "the edit is fresh");
        assert!(decision.is_decided());
        let text = printed.text();
        match mode {
            FailMode::Open => assert_eq!(text, "", "a PM or agent call runs"),
            FailMode::Closed => {
                assert!(text.contains("before its deadline"), "{text}");
                assert!(text.contains(&guard_policy::GUARD_TIMEOUT.tag()), "{text}");
            }
        }
    }
}

#[test]
fn a_slow_judgement_is_decided_by_the_watchdog() {
    // #10641 timeout arm: the judgement is still running at the deadline. The
    // watchdog refuses a write (GP-049, with the recovery note) and lets an
    // allowlisted command through; the late judgement then prints nothing.
    for (payload, want_deny) in [(write_call(), true), (doctor_call(), false)] {
        let decision: &'static Decision = Box::leak(Box::new(Decision::new()));
        let out = SharedOut::default();
        let (tx, rx) = mpsc::channel();
        let wait = std::time::Duration::from_millis(50);
        spawn_watchdog(
            decision,
            wait,
            idle_clock(),
            FailMode::Closed,
            move || Some(payload),
            out.clone(),
            move || {
                let _ = tx.send(());
            },
        );
        let slow = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            decision.print_once(&mut std::io::sink(), &"the late judgement")
        });
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .expect("the watchdog fired");
        let text = out.text();
        if want_deny {
            assert!(text.contains("\"permissionDecision\":\"deny\""), "{text}");
            assert!(text.contains(&guard_policy::GUARD_TIMEOUT.tag()), "{text}");
            assert!(text.contains("before its deadline"), "{text}");
        } else {
            assert!(
                text.is_empty(),
                "an allowlisted call prints nothing: {text}"
            );
        }
        assert!(decision.is_decided());
        assert!(
            !slow.join().expect("join"),
            "the late judgement prints nothing"
        );
    }
}

/// 🔴 REGRESSION (#12435): in a PM or agent session the watchdog's
/// deadline allows a write, printing nothing, instead of the GP-049 deny.
#[test]
fn a_pm_session_watchdog_allows_a_write_12435() {
    let decision: &'static Decision = Box::leak(Box::new(Decision::new()));
    let out = SharedOut::default();
    let (tx, rx) = mpsc::channel();
    spawn_watchdog(
        decision,
        std::time::Duration::from_millis(50),
        idle_clock(),
        FailMode::Open,
        || Some(write_call()),
        out.clone(),
        move || {
            let _ = tx.send(());
        },
    );
    rx.recv_timeout(std::time::Duration::from_secs(10))
        .expect("the watchdog fired");
    assert_eq!(out.text(), "", "a PM or agent timeout prints no deny");
    assert!(decision.is_decided(), "the allow claims the decision");
}

/// 🔴 REGRESSION (#12435): in a PM or agent session a guard that errors or
/// panics allows a write instead of the GP-003 deny.
#[tokio::test]
async fn a_pm_session_guard_error_or_panic_allows_12435() {
    let failing = async { Err(anyhow::anyhow!("config unreadable")) };
    assert_eq!(
        fail_closed(failing, FailMode::Open, || false, || Some(write_call())).await,
        None
    );
    assert_eq!(
        fail_closed(
            panicking_guard(),
            FailMode::Open,
            || false,
            || Some(write_call())
        )
        .await,
        None
    );
}

#[test]
fn the_deadline_leaves_a_margin_inside_the_hook_timeout() {
    // The PM hook entry registers `timeout: 10` (`session_launch::settings`).
    let hook_timeout = crate::commands::hook_stdin::REGISTERED_HOOK_TIMEOUT;
    let budgets = crate::commands::hook_stdin::PM_GUARD_STDIN_TIMEOUT
        + crate::commands::pm_guard_deny_log::AUDIT_POST_TIMEOUT;
    assert!(
        GUARD_DEADLINE >= budgets,
        "a slow read plus its audit still decides itself"
    );
    assert!(hook_timeout - GUARD_DEADLINE >= std::time::Duration::from_secs(2));
}

#[test]
fn the_watchdog_is_armed_in_release_builds_only() {
    // #10641 (Architect ruling, option 3): a later edit cannot silently drop
    // the watchdog from release, nor arm it in debug. `run` reaches the
    // watchdog only through this gate.
    assert_eq!(watchdog_enabled(), !cfg!(debug_assertions));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("src/bin/tm/commands/pm_guard_refusal.rs");
    let text = std::fs::read_to_string(&path).expect("read pm_guard_refusal.rs");
    let body = text
        .split("pub(crate) async fn run(")
        .nth(1)
        .expect("run is defined");
    let gate = body
        .find("if watchdog_enabled()")
        .expect("run gates the watchdog");
    let arm = body.find("spawn_watchdog(").expect("run arms the watchdog");
    assert!(gate < arm, "the watchdog is armed inside the gate");
}

#[test]
fn hook_mode_runs_the_guard_through_this_wrapper() {
    // The critic's wiring pin: `tm hook --pm-guard` reaches `run`, not the bare guard.
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin/tm/commands/hook_mode.rs");
    let text = std::fs::read_to_string(&path).expect("read hook_mode.rs");
    assert!(
        text.contains("pm_guard_refusal::run(url, started)"),
        "{text}"
    );
    assert!(!text.contains("pm_guard::pm_guard("), "{text}");
}

#[test]
fn the_failure_note_names_every_recovery_command() {
    for part in [
        "tm doctor",
        "tm install",
        "cargo install trusty-mpm",
        "[pm_guard] enabled = false",
    ] {
        assert!(RECOVERY_NOTE.contains(part), "{part}");
    }
}
