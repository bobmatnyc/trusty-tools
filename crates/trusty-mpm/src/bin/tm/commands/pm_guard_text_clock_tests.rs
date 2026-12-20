//! Tests for `pm_guard_text_clock.rs`.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

use super::*;
use crate::commands::pm_guard_bash::{
    Pane, PaneProbe, evaluate_architect_pane, split_heredoc_bodies,
};

thread_local! {
    /// The stretches this thread marked.
    static STRETCHES: Cell<usize> = const { Cell::new(0) };
    /// This thread's clock, so tests that run beside it do not share one.
    static CLOCK: &'static TextClock = Box::leak(Box::new(TextClock::new()));
    /// What [`step`] runs, once.
    static PAUSE: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
}

/// Count a stretch [`stretch`] opens in a test build.
pub(super) fn count_stretch() {
    STRETCHES.set(STRETCHES.get() + 1);
}

/// The clock [`reading`] uses on this thread.
pub(crate) fn this_thread() -> &'static TextClock {
    CLOCK.with(|clock| *clock)
}

/// Run `pause` at the next [`step`] of this thread.
pub(crate) fn pause_at_next_step(pause: impl FnOnce() + 'static) {
    PAUSE.set(Some(Box::new(pause)));
}

/// A step of the guard's counted work (`work_budget::spend`,
/// `scan_work::charge`).
pub(crate) fn step() {
    if let Some(pause) = PAUSE.take() {
        pause();
    }
}

/// No tmux server runs.
pub(crate) struct NoPanes;

impl PaneProbe for NoPanes {
    fn architect_live(&self) -> Result<bool, String> {
        Ok(false)
    }
    fn panes(&self, _server: &[String]) -> Result<Vec<Pane>, String> {
        Ok(Vec::new())
    }
    fn current_pane(&self) -> Option<String> {
        None
    }
}

const LIMIT: Duration = Duration::from_millis(200);

/// A clock on which earlier stretches took `ended`.
fn clock(ended: Duration) -> TextClock {
    let clock = TextClock::new();
    clock.lock().ended = ended;
    clock
}

/// Both halves of the rule: a stretch runs now, and text took half the limit.
#[test]
fn only_a_long_stretch_that_is_still_running_ran_out() {
    // Nothing is marked: the time went to a disk, daemon or process read.
    assert!(!clock(Duration::ZERO).ran_out(LIMIT));
    // Text took long, but the deadline falls in another read.
    assert!(!clock(LIMIT).ran_out(LIMIT));
    // The time went to another read, and text reading has only begun.
    let fresh = clock(Duration::ZERO);
    assert!(!fresh.reading(|| fresh.ran_out(Duration::from_secs(3_600))));
    // Text took long, and it still runs.
    let long = clock(LIMIT / 2);
    assert!(long.reading(|| long.ran_out(LIMIT)));
    let one = clock(Duration::ZERO);
    assert!(one.reading(|| {
        std::thread::sleep(LIMIT / 2);
        one.ran_out(LIMIT)
    }));
}

/// #13861: a payload that arrived late had only the time since it arrived.
/// Text that still runs and took half of that ran out, however long the stdin
/// read, or a pause of the process during it, took. A read after the payload
/// that used up that time keeps the answer, and with no payload the limit
/// stands.
#[test]
fn a_late_payload_whose_text_still_runs_ran_out_13861() {
    // The deadline counts from a start long ago: the stdin read took it.
    let limit = Duration::from_secs(3_600);
    let late = TextClock::new();
    late.reading(|| {
        late.payload_arrived();
        assert!(late.ran_out(limit), "the text runs and had no more time");
    });
    assert!(!late.ran_out(limit), "the deadline falls in another read");
    let hung = TextClock::new();
    hung.payload_arrived();
    hung.outside(|| std::thread::sleep(LIMIT));
    assert!(
        !hung.reading(|| hung.ran_out(limit)),
        "a read took the time"
    );
    let none = TextClock::new();
    assert!(
        !none.reading(|| none.ran_out(limit)),
        "no payload: the limit"
    );
}

/// #13861: the guard's record of its payload marks the arrival on the
/// process clock, and the first mark stands.
#[test]
fn recording_the_payload_marks_its_arrival_13861() {
    crate::commands::pm_guard_refusal::record_payload(&serde_json::json!({}));
    let first = TEXT_CLOCK.lock().arrived;
    assert!(first.is_some(), "the payload's arrival is marked");
    TEXT_CLOCK.payload_arrived();
    assert_eq!(TEXT_CLOCK.lock().arrived, first, "the first mark stands");
}

/// #13887: a disk, daemon or process read inside a stretch is off the clock;
/// the stretch runs again when it ends, also by an unwind, and a stretch
/// opened inside the read does not count.
#[test]
fn an_outside_read_pauses_the_stretch_and_an_unwind_resumes_it_13887() {
    let clock = clock(LIMIT);
    clock.reading(|| {
        assert!(clock.ran_out(LIMIT), "the stretch runs");
        clock.outside(|| {
            assert!(!clock.ran_out(LIMIT), "a read pauses it");
            clock.reading(|| assert!(!clock.ran_out(LIMIT), "nested text inside a read"));
            assert!(!clock.ran_out(LIMIT));
        });
        assert!(clock.ran_out(LIMIT), "the stretch runs again");
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            clock.outside(|| std::panic::resume_unwind(Box::new(())))
        }));
        assert!(unwound.is_err());
        assert!(clock.ran_out(LIMIT), "an unwind ends the read");
    });
    assert!(!clock.ran_out(LIMIT), "the stretch ended");
    // Time spent in the read is not text time.
    let fresh = TextClock::new();
    fresh.reading(|| {
        fresh.outside(|| std::thread::sleep(LIMIT));
        assert!(!fresh.ran_out(LIMIT), "the read's time is not counted");
    });
}

#[test]
fn nested_stretches_and_unwinds_end_the_stretch_once() {
    let clock = clock(LIMIT);
    clock.reading(|| {
        clock.reading(|| ());
        assert!(clock.ran_out(LIMIT), "the outer stretch still runs");
    });
    assert!(!clock.ran_out(LIMIT));
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        clock.reading(|| std::panic::resume_unwind(Box::new(())))
    }));
    assert!(unwound.is_err());
    assert!(!clock.ran_out(LIMIT), "an unwind ends the stretch");
}

/// The parse of a command, the `tm` verb walk, the tmux walk and the search
/// for here-document operators are on the clock.
#[test]
fn the_text_readers_are_on_the_clock() {
    use crate::commands::pm_guard_bash::fleet_relaunch::evaluate_fleet_relaunch;
    use crate::commands::pm_guard_secret_script::presence_key::evaluate_script_body_presence_key;

    let stretches = |read: &dyn Fn()| {
        let before = STRETCHES.get();
        read();
        STRETCHES.get() - before
    };
    let cwd = std::path::Path::new("/no-such-dir");
    let parse = || drop(evaluate_script_body_presence_key("echo a", cwd));
    assert!(stretches(&parse) > 0, "the parse");
    let walk = || drop(evaluate_fleet_relaunch("echo a"));
    assert!(stretches(&walk) > 0, "the verb walk");
    let tmux = || drop(evaluate_architect_pane("echo a", &NoPanes));
    assert_eq!(stretches(&tmux), 1, "the tmux walk");
    let heredocs = || drop(split_heredoc_bodies("cat <<E\na\nE\n"));
    assert_eq!(stretches(&heredocs), 1, "the here-document operators");
}

/// No repository facts: every question is unanswered.
pub(crate) struct NoGit;

impl crate::commands::pm_guard_bash::GitProbe for NoGit {
    fn default_branch(&self, _dir: &std::path::Path, _remote: &str) -> Option<String> {
        None
    }
    fn current_branch(&self, _dir: &std::path::Path) -> Option<String> {
        None
    }
    fn has_remote(&self, _dir: &std::path::Path, _name: &str) -> Option<bool> {
        None
    }
    fn config(&self, _dir: &std::path::Path, _key: &str) -> Option<Vec<String>> {
        None
    }
}

/// A rule the guard runs on a Bash command, as a call on the command alone.
pub(crate) type Rule<'a> = (&'static str, Box<dyn Fn(&str) + 'a>);

/// #13887: the rules that read a Bash command's text, judged from a scratch
/// directory with a scratch home. Each command is judged only, never run.
pub(crate) struct Rules {
    dir: tempfile::TempDir,
}

impl Rules {
    pub(crate) fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("home")).expect("mkdir home");
        Self { dir }
    }

    fn cwd(&self) -> &std::path::Path {
        self.dir.path()
    }

    fn payload(&self, command: &str) -> serde_json::Value {
        serde_json::json!({ "session_id": "s-13887", "cwd": self.cwd().display().to_string(),
                            "tool_name": "Bash", "tool_input": { "command": command } })
    }

    fn env(&self) -> crate::commands::pm_guard_trust_anchor::HookEnv {
        crate::commands::pm_guard_trust_anchor::HookEnv {
            home: Some(self.cwd().join("home")),
            ..Default::default()
        }
    }

    /// Every rule, by name.
    pub(crate) fn each(&self) -> Vec<Rule<'_>> {
        use crate::commands::pm_guard_architect_envfile::evaluate_secret_file_read_gated;
        use crate::commands::pm_guard_bash::worktree_remove::live_root_removal::delete_refusal;
        use crate::commands::pm_guard_bash::{
            DispatchIdentity, deny_linked_worktree_head_move, deny_main_checkout_head_move,
            evaluate_bash_command, evaluate_main_checkout_commit_command,
            evaluate_main_checkout_destructive_command, evaluate_main_checkout_head_switch,
            evaluate_read_only_dispatch_command, evaluate_secret_file_copy_command,
            evaluate_worktree_add, evaluate_worktree_remove_command, extract_shell_edit_target,
            unclassifiable_reason,
        };
        use crate::commands::pm_guard_cost::is_persistence_escape;
        use crate::commands::pm_guard_floor::{ArchitectGate, Probes, evaluate_floors};
        use crate::commands::pm_guard_write_boundary::evaluate_main_checkout_write;
        use crate::commands::{pm_guard_build_lease, pm_guard_stale_copy, pm_guard_trust_anchor};
        use trusty_mpm::core::config::MpmConfig;

        const URL: &str = "http://127.0.0.1:9";
        let cwd = self.cwd();
        let floors = move |bypassed: bool| {
            move |c: &str| {
                let p = self.payload(c);
                let gate = ArchitectGate::new(&p, self.env(), MpmConfig::default);
                let probes = Probes {
                    git: &NoGit,
                    panes: &NoPanes,
                };
                drop(evaluate_floors(&p, cwd, &gate, &probes, bypassed));
            }
        };
        let gated = move |rule: fn(&serde_json::Value, &ArchitectGate<'_>, &std::path::Path)| {
            move |c: &str| {
                let p = self.payload(c);
                let gate = ArchitectGate::new(&p, self.env(), MpmConfig::default);
                rule(&p, &gate, cwd);
            }
        };
        let input = move |c: &str| self.payload(c)["tool_input"].clone();
        fn run(future: std::pin::Pin<Box<dyn std::future::Future<Output = bool> + '_>>) {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            let _ = rt.block_on(future);
        }
        vec![
            ("floors", Box::new(floors(false))),
            ("floors, bypassed", Box::new(floors(true))),
            (
                "trust anchor",
                Box::new(move |c: &str| {
                    let p = self.payload(c);
                    drop(pm_guard_trust_anchor::evaluate(
                        &p,
                        &self.env(),
                        MpmConfig::default,
                    ));
                }),
            ),
            (
                "secret read",
                Box::new(gated(|p, gate, cwd| {
                    drop(evaluate_secret_file_read_gated(
                        "Bash",
                        p.get("tool_input"),
                        cwd,
                        gate,
                    ));
                })),
            ),
            (
                "head move",
                Box::new(gated(|p, gate, cwd| {
                    let c = p["tool_input"]["command"].as_str().unwrap_or_default();
                    run(Box::pin(deny_main_checkout_head_move(
                        URL,
                        "s-13887",
                        p,
                        (c, cwd),
                        gate,
                    )));
                })),
            ),
            (
                "linked head move",
                Box::new(gated(|p, gate, cwd| {
                    let c = p["tool_input"]["command"].as_str().unwrap_or_default();
                    run(Box::pin(deny_linked_worktree_head_move(
                        URL,
                        "s-13887",
                        p,
                        (c, cwd, false),
                        gate,
                    )));
                })),
            ),
            (
                "unclassifiable",
                Box::new(|c: &str| drop(unclassifiable_reason(c))),
            ),
            (
                "read-only dispatch",
                Box::new(move |c: &str| {
                    drop(evaluate_read_only_dispatch_command(c, &self.payload(c)));
                }),
            ),
            (
                "worktree add",
                Box::new(move |c: &str| drop(evaluate_worktree_add(c, cwd))),
            ),
            (
                "delete",
                Box::new(move |c: &str| drop(delete_refusal(c, cwd, false))),
            ),
            (
                "secret copy",
                Box::new(move |c: &str| drop(evaluate_secret_file_copy_command(c, cwd))),
            ),
            (
                "main checkout destructive",
                Box::new(move |c: &str| drop(evaluate_main_checkout_destructive_command(c, cwd))),
            ),
            (
                "head switch",
                Box::new(move |c: &str| drop(evaluate_main_checkout_head_switch(c, cwd, true))),
            ),
            (
                "commit",
                Box::new(move |c: &str| drop(evaluate_main_checkout_commit_command(c, cwd))),
            ),
            (
                "stale copy",
                Box::new(move |c: &str| {
                    drop(pm_guard_stale_copy::evaluate_stale_copy(
                        "Bash",
                        Some(&input(c)),
                        cwd,
                    ));
                }),
            ),
            (
                "worktree remove",
                Box::new(move |c: &str| {
                    let p = self.payload(c);
                    let who = DispatchIdentity::from_payload(&p);
                    drop(evaluate_worktree_remove_command(c, true, who, cwd));
                }),
            ),
            (
                "build lease",
                Box::new(move |c: &str| {
                    drop(pm_guard_build_lease::evaluate("Bash", Some(&input(c)), cwd));
                }),
            ),
            (
                "bash command",
                Box::new(|c: &str| {
                    let _ = evaluate_bash_command(c);
                }),
            ),
            (
                "edit target",
                Box::new(|c: &str| drop(extract_shell_edit_target(c))),
            ),
            (
                "write boundary",
                Box::new(move |c: &str| {
                    drop(evaluate_main_checkout_write("Bash", Some(&input(c)), cwd));
                }),
            ),
            (
                "persistence",
                Box::new(move |c: &str| {
                    let _ = is_persistence_escape("Bash", Some(&input(c)));
                }),
            ),
        ]
    }
}

/// #13887: commands of cheap text with a protected write at one end, and
/// ordinary commands that reach the directory, git and copy rules.
pub(crate) fn long_commands() -> Vec<String> {
    let write = "echo x > ~/.trusty-mpm/config.toml\n"; // path-literal: allow (guard input)
    let newlines = "\n".repeat(200);
    let heredocs = "a <<E\nx\nE\n".repeat(20);
    vec![
        format!("a {newlines}{write}"),
        format!("{write}{newlines}"),
        format!("{heredocs}{write}"),
        format!("{write}{heredocs}"),
    ]
}

/// The commands the sweep judges: [`long_commands`] and ordinary ones.
fn swept_commands() -> Vec<String> {
    let mut commands = long_commands();
    commands.extend(
        [
            "D=/tmp/p; O=$D/out; cd $D && env -C $D tee $O; git commit -am x; rm -rf build",
            "cp .env /tmp/x; git worktree add /tmp/wt -b x && git worktree remove /tmp/wt",
            "git merge main; git checkout main; git push --force origin main",
            "bash -c 'cd /tmp && printf -v X %s y; echo $X > f' | tee out.md",
            "tmux kill-server; tm fleet relaunch; sed -i s/a/b/ f.rs",
        ]
        .map(str::to_owned),
    );
    commands
}

/// #13887, #13861: every step of every rule's text work is on the clock, so a
/// deadline anywhere in it finds a running stretch and refuses; a step inside
/// a disk, daemon or process read would not be.
#[test]
fn every_step_of_every_rule_is_on_the_clock_13887() {
    use std::rc::Rc;

    /// Record at every step whether a stretch runs, while `on` holds.
    fn watch(on: Rc<Cell<bool>>, seen: Rc<std::cell::RefCell<Vec<bool>>>) {
        pause_at_next_step(move || {
            if on.get() {
                seen.borrow_mut()
                    .push(this_thread().ran_out(Duration::ZERO));
                watch(on, seen);
            }
        });
    }
    let rules = Rules::new();
    let (mut off, mut stepless) = (Vec::new(), Vec::new());
    for (name, rule) in rules.each() {
        let mut steps = 0;
        for (at, command) in swept_commands().iter().enumerate() {
            let on = Rc::new(Cell::new(true));
            let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
            watch(Rc::clone(&on), Rc::clone(&seen));
            rule(command);
            on.set(false);
            let seen = seen.borrow();
            steps += seen.len();
            if let Some(step) = seen.iter().position(|counted| !counted) {
                off.push(format!(
                    "{name}: command {at}, step {step} of {}",
                    seen.len()
                ));
            }
        }
        if steps == 0 {
            stepless.push(name);
        }
    }
    assert!(off.is_empty(), "steps off the clock: {off:#?}");
    assert_eq!(stepless, NO_STEPS, "rules that took no step");
}

/// Rules that take no step on the swept commands: the read-only dispatch rule
/// reads only a read-only agent's call, and the stale-copy rule only a project
/// that configures it.
const NO_STEPS: [&str; 2] = ["read-only dispatch", "stale copy"];
