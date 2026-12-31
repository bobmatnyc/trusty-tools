//! Unit tests for the guided-default session-picker UX (#1705).
//!
//! Why: the guided-default must correctly detect GitHub projects, show a
//! readable session list, gracefully degrade for non-TTY callers, and
//! correctly derive the managed workspace path. These properties can be
//! checked without a live daemon.
//! What: tests for `derive_project`, `parse_picker_choice`, `tty_gate`,
//! `print_project_context`, `print_non_tty_hint`, and the fallback path.
//! Test: `cargo test -p trusty-mpm -- tests_behavior_c` runs this suite;
//! no network or tmux required.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::commands::first_run::needs_first_run_clone;

/// Serialises tests that set REPOS_ROOT_ENV via std::env::set_var.
///
/// Why: `std::env::set_var` is not thread-safe across concurrent tests (#1780).
/// Two tests that both manipulate the same env key will race unless they acquire
/// this lock first.
/// What: a module-level Mutex<()>; tests hold it for the duration of their
/// set_var / call / restore cycle so the env change is never visible to another
/// concurrent test.
/// Test: prevents `needs_first_run_clone_returns_none_when_clone_exists` from
/// racing `needs_first_run_clone_returns_some_when_no_clone`.
static ENV_MUTEX: Mutex<()> = Mutex::new(());
// #6542: the fallback runs only through the private-tmux wrapper.
use crate::commands::guided::{
    CwdProject, NestedFallbackAction, NonGitFallbackPlan, classify_cwd_project, cwd_owns_git_entry,
    derive_project, format_project_context_row, github_host, guard_managed_sessions,
    inplace_self_relaunch_hint, is_github_remote, ls_tree_reports_tracked_dir,
    managed_pane_settle_pending_message, nested_fallback_action, nested_guard_notice,
    non_github_refusal_message, plan_non_git_fallback, print_non_tty_hint, print_project_context,
    tty_gate, untracked_ancestor_message,
};
use crate::commands::guided_launch::spawn_progress_message;
use crate::commands::guided_resume::{
    ResumeAction, is_zombie, needs_restart, panes_prove_session_dead, parse_pane_probes,
    plan_resume, resume_classification_state, session_runtime_live_with_bin,
};
use crate::tests_behavior_b::run_fallback_default;
// #3873: the CLI's dead-runtime verdict composes the daemon's OWN liveness
// primitives rather than reimplementing them, so the tests exercise that
// composition directly.
use trusty_mpm::daemon::orphan_gc::AlwaysIdleProbe;
// The picker decision enum + parser moved to the shared `session_picker` module.
use crate::commands::picker_launch_new::LaunchIsolation;
use crate::commands::session_picker::{LaunchNewRequest, PickerDecision};

/// [`crate::commands::session_picker::parse_picker_choice`] with the pre-#3552
/// bare-Enter target.
///
/// Why: #3552 gave the parser a `default_idx` so `[s]`/`/<text>` can reorder
/// the menu without repointing what Enter does. Every test below predates the
/// pin and asserts the `default_idx = 0` behavior it always asserted, so the
/// shim states that once here rather than repeating a literal `0` at each call.
fn parse_picker_choice(
    line: &str,
    sessions: &[trusty_mpm::client::ManagedSessionSummary],
    first_needs_restart: bool,
) -> PickerDecision {
    crate::commands::session_picker::parse_picker_choice(line, sessions, 0, first_needs_restart)
}

// ── parse_picker_choice ───────────────────────────────────────────────────────

#[test]
fn guided_picker_bare_enter_no_sessions_launches_new() {
    // Why: bare Enter with no sessions must launch a new session, not hang.
    assert_eq!(
        parse_picker_choice("", &[], false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    assert_eq!(
        parse_picker_choice("  \t", &[], false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
}

#[test]
fn guided_picker_bare_enter_live_session_resumes_first() {
    // Why: bare Enter when the most-recent session is LIVE (not needing a
    // restart) must resume it directly — attaching to a live pane is safe,
    // it never destroys anything (#2148).
    assert_eq!(
        parse_picker_choice("", &picker_fixture(1, &[]), false),
        PickerDecision::Resume(0)
    );
    assert_eq!(
        parse_picker_choice("  ", &picker_fixture(3, &[]), false),
        PickerDecision::Resume(0)
    );
}

#[test]
fn guided_picker_bare_enter_stopped_session_requires_confirm() {
    // #2148: bare Enter must NOT silently restart (kill+recreate the tmux pane
    // of) a stopped/errored session — the operator must type the number.
    assert_eq!(
        parse_picker_choice("", &picker_fixture(1, &[]), true),
        PickerDecision::ConfirmRestart(0)
    );
    assert_eq!(
        parse_picker_choice("  ", &picker_fixture(3, &[]), true),
        PickerDecision::ConfirmRestart(0)
    );
}

#[test]
fn guided_picker_bare_enter_unresumable_session_blocked() {
    // #2595: bare Enter must NEVER resume/restart a session whose workspace
    // is gone for good — no confirmation prompt would help, since the resume
    // is guaranteed to fail (#2577/#2594). This takes priority over
    // `ConfirmRestart` (`first_needs_restart=true` here too — a dead session
    // is ALWAYS stopped/errored, so both flags are set; `Unresumable` must win).
    assert_eq!(
        parse_picker_choice("", &picker_fixture(1, &[true]), true),
        PickerDecision::Unresumable(0)
    );
    assert_eq!(
        parse_picker_choice("  ", &picker_fixture(3, &[true, false, false]), true),
        PickerDecision::Unresumable(0)
    );
}

#[test]
fn guided_picker_numeric_unresumable_session_blocked() {
    // #2595: an EXPLICIT numeric choice must ALSO be blocked when it targets a
    // dead session — the pre-#2595 comment on the numeric branch ("always
    // restarts/resumes directly") is no longer true for this one case.
    assert_eq!(
        parse_picker_choice("2", &picker_fixture(3, &[false, true, false]), false),
        PickerDecision::Unresumable(1)
    );
    // A live session at a DIFFERENT index must still resume normally even
    // when another slot in the same menu is dead.
    assert_eq!(
        parse_picker_choice("1", &picker_fixture(3, &[false, true, false]), false),
        PickerDecision::Resume(0)
    );
}

#[test]
fn guided_picker_numeric_deleted_slot_blocked() {
    // #3034: typing a slot number the daemon reports as deleted must be a
    // clear, explicit outcome — never a silent fallthrough to whichever
    // session now occupies a neighboring row.
    let sessions = vec![
        at_slot(make_session("s1", "active", None), 1),
        deleted_slot(2),
        at_slot(make_session("s3", "active", None), 3),
    ];
    assert_eq!(
        parse_picker_choice("2", &sessions, false),
        PickerDecision::SlotDeleted(1)
    );
    // A live neighbor's number must still resolve normally.
    assert_eq!(
        parse_picker_choice("3", &sessions, false),
        PickerDecision::Resume(2)
    );
}

#[test]
fn guided_picker_bare_enter_on_deleted_first_slot_blocked() {
    // #3034: if slot 1 itself was deleted, bare Enter (which defaults to the
    // first displayed row) must report the tombstone, never silently resume
    // whatever now happens to be first in the vec.
    let sessions = vec![
        deleted_slot(1),
        at_slot(make_session("s2", "active", None), 2),
    ];
    assert_eq!(
        parse_picker_choice("", &sessions, false),
        PickerDecision::SlotDeleted(0)
    );
}

#[test]
fn guided_picker_delete_prefix_on_deleted_slot_blocked() {
    // #3034: `d<N>` on an already-deleted slot must not double-delete or
    // silently no-op — it resolves to the same clear `SlotDeleted` outcome.
    let sessions = vec![
        at_slot(make_session("s1", "active", None), 1),
        deleted_slot(2),
    ];
    assert_eq!(
        parse_picker_choice("d2", &sessions, false),
        PickerDecision::SlotDeleted(1)
    );
}

#[test]
fn guided_picker_launch_new_uses_highest_slot_with_gaps() {
    // #3034: the "launch new" marker must be (highest DISPLAYED slot) + 1,
    // not `sessions.len() + 1` — a tombstoned/filtered gap must not shift it.
    let sessions = vec![
        at_slot(make_session("s1", "active", None), 1),
        deleted_slot(5),
    ];
    assert_eq!(
        parse_picker_choice("6", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    // The old `len()+1` value (3) must NOT be treated as launch-new here.
    assert_eq!(
        parse_picker_choice("3", &sessions, false),
        PickerDecision::Unrecognised
    );
}

#[test]
fn guided_picker_delete_parses_d_prefix() {
    // #2304: `d<N>` / `d <N>` selects the session whose stable slot is N.
    assert_eq!(
        parse_picker_choice("d1", &picker_fixture(1, &[]), false),
        PickerDecision::Delete(0)
    );
    assert_eq!(
        parse_picker_choice("d2", &picker_fixture(3, &[]), true),
        PickerDecision::Delete(1)
    );
    assert_eq!(
        parse_picker_choice("D3\n", &picker_fixture(3, &[]), false),
        PickerDecision::Delete(2)
    );
    assert_eq!(
        parse_picker_choice("d 2", &picker_fixture(3, &[]), false),
        PickerDecision::Delete(1)
    );
}

#[test]
fn guided_picker_delete_out_of_range_unrecognised() {
    // A `d`-prefixed choice matching no displayed slot (or non-numeric) is
    // rejected — never falls through to the resume/launch branches.
    assert_eq!(
        parse_picker_choice("d4", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("d0", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("dx", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
}

#[test]
fn guided_picker_q_returns_quit() {
    // Why: "q" must quit cleanly without touching tmux or the daemon.
    assert_eq!(parse_picker_choice("q", &[], false), PickerDecision::Quit);
    assert_eq!(
        parse_picker_choice("q", &picker_fixture(3, &[]), true),
        PickerDecision::Quit
    );
}

#[test]
fn guided_picker_q_uppercase_returns_quit() {
    // Why: "Q" must be treated identically to "q" (case-insensitive).
    assert_eq!(
        parse_picker_choice("Q", &picker_fixture(2, &[]), false),
        PickerDecision::Quit
    );
    assert_eq!(parse_picker_choice("Q\n", &[], false), PickerDecision::Quit);
}

#[test]
fn guided_picker_numeric_valid_resumes() {
    // Why: "[N]" matching a live session's slot must resume it — an EXPLICIT
    // numeric choice always dispatches directly, regardless of
    // `first_needs_restart` (that flag only gates bare Enter).
    assert_eq!(
        parse_picker_choice("1", &picker_fixture(1, &[]), true),
        PickerDecision::Resume(0)
    );
    assert_eq!(
        parse_picker_choice("1", &picker_fixture(3, &[]), true),
        PickerDecision::Resume(0)
    );
    assert_eq!(
        parse_picker_choice("2", &picker_fixture(3, &[]), false),
        PickerDecision::Resume(1)
    );
    assert_eq!(
        parse_picker_choice("3", &picker_fixture(3, &[]), false),
        PickerDecision::Resume(2)
    );
    // With newline (as stdin read_line returns)
    assert_eq!(
        parse_picker_choice("2\n", &picker_fixture(3, &[]), false),
        PickerDecision::Resume(1)
    );
}

#[test]
fn guided_picker_numeric_launch_new() {
    // Why: "[highest slot + 1]" must always launch a new session.
    assert_eq!(
        parse_picker_choice("1", &[], false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    assert_eq!(
        parse_picker_choice("4", &picker_fixture(3, &[]), false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
}

#[test]
fn guided_picker_stale_daemon_slots_render_distinct_incrementing_choices() {
    // #3678: a daemon that predates #3034 omits `slot`/`deleted` from its
    // response entirely, so `#[serde(default)]` decodes EVERY row's `slot`
    // to the shared `0` sentinel — exactly the shape `make_session` produces
    // by default (slot: 0) when nothing calls `at_slot`/`picker_fixture`.
    // Before the #3678 fix, every choice below would have resolved to
    // `Resume(0)` (the first row) and "launch new" would always sit at a
    // fixed `[1]` regardless of list length. The picker must instead treat
    // this as a stale-daemon menu and fall back to distinct, incrementing
    // 1-based positions for this listing.
    let sessions = vec![
        make_session("s1", "active", None),
        make_session("s2", "active", None),
        make_session("s3", "active", None),
    ];
    assert_eq!(
        parse_picker_choice("1", &sessions, false),
        PickerDecision::Resume(0)
    );
    assert_eq!(
        parse_picker_choice("2", &sessions, false),
        PickerDecision::Resume(1)
    );
    assert_eq!(
        parse_picker_choice("3", &sessions, false),
        PickerDecision::Resume(2)
    );
    // "launch new" follows the last positional row (4 = count + 1), not a
    // fixed `1` (the pre-fix `sessions.last().slot + 1 == 0 + 1` bug).
    assert_eq!(
        parse_picker_choice("4", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
}

#[test]
fn guided_picker_stale_daemon_numeric_choice_resolves_correct_row() {
    // #3678 selection-mapping regression: previously EVERY numeric choice
    // resolved to the FIRST row, because every session's `.slot` decoded to
    // the same `0` sentinel and the by-slot lookup (`Vec::position`) always
    // returns the first match. Typing "2" must resolve to the SECOND row
    // (index 1), never the first.
    let sessions = vec![
        make_session("s1", "active", None),
        make_session("s2", "active", None),
        make_session("s3", "active", None),
    ];
    assert_eq!(
        parse_picker_choice("2", &sessions, false),
        PickerDecision::Resume(1),
        "typing 2 must resolve to the second row, not always the first"
    );
    assert_ne!(
        parse_picker_choice("2", &sessions, false),
        PickerDecision::Resume(0)
    );
}

#[test]
fn guided_picker_out_of_range_unrecognised() {
    // Why: a number matching no displayed slot and not the launch-new marker
    // must not silently resume or launch — it must be rejected cleanly.
    assert_eq!(
        parse_picker_choice("5", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("100", &picker_fixture(1, &[]), false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("0", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
}

#[test]
fn guided_picker_non_numeric_unrecognised() {
    // Why: arbitrary text input must be rejected without panicking.
    assert_eq!(
        parse_picker_choice("abc", &picker_fixture(2, &[]), false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("exit", &[], false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("1a", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
}

#[test]
fn guided_picker_ls_returns_list_sessions() {
    // Why: #3863 — "ls" must re-print the list, not resume/launch/quit, and
    // must work regardless of case, surrounding whitespace, or whether the
    // list is empty.
    assert_eq!(
        parse_picker_choice("ls", &picker_fixture(3, &[]), false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("LS", &picker_fixture(3, &[]), false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("ls\n", &[], false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("  ls  ", &picker_fixture(1, &[]), false),
        PickerDecision::ListSessions
    );
}

#[test]
fn guided_picker_list_returns_list_sessions() {
    // Why: #3863 — "list" is the accepted long form, same semantics as "ls".
    assert_eq!(
        parse_picker_choice("list", &picker_fixture(3, &[]), false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("List", &picker_fixture(3, &[]), false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("LIST\n", &[], false),
        PickerDecision::ListSessions
    );
}

#[test]
fn guided_picker_ls_does_not_shadow_launch_new_or_delete_prefix() {
    // Why: guard against a careless implementation matching "ls"/"list" as a
    // substring prefix rather than the whole trimmed token — must not
    // swallow legitimate `d<N>`/`r<N>` input or other look-alikes.
    assert_eq!(
        parse_picker_choice("list1", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
    assert_eq!(
        parse_picker_choice("lsx", &picker_fixture(3, &[]), false),
        PickerDecision::Unrecognised
    );
}

#[test]
fn guided_picker_n_launches_new_unnamed() {
    // #4965: bare `n` is the slot-independent alias for the numeric
    // launch-new choice — same outcome, nothing to memorize. Case-insensitive
    // like `d`/`r`/`q`, and a whitespace-only remainder is still "unnamed",
    // never an empty `name_hint` the daemon would have to fall back on.
    assert_eq!(
        parse_picker_choice("n", &picker_fixture(3, &[]), false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    assert_eq!(
        parse_picker_choice("N", &picker_fixture(3, &[]), false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    assert_eq!(
        parse_picker_choice("n\n", &[], false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    assert_eq!(
        parse_picker_choice("  n  ", &picker_fixture(1, &[]), true),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    assert_eq!(
        parse_picker_choice("n   ", &picker_fixture(3, &[]), false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed()),
        "a whitespace-only remainder must launch unnamed, not with an empty name"
    );
}

#[test]
fn guided_picker_n_with_argument_carries_name_hint() {
    // #4965: `n <name>` — the whitespace separator is REQUIRED — carries the
    // name through as `name_hint`, already sanitized (see
    // `guided_picker_n_sanitizes_the_name_cli_side`).
    assert_eq!(
        parse_picker_choice("n auth-refactor", &picker_fixture(3, &[]), false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("auth-refactor"))
    );
    assert_eq!(
        parse_picker_choice("N auth-refactor\n", &[], false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("auth-refactor"))
    );
    assert_eq!(
        parse_picker_choice("n   auth-refactor   ", &picker_fixture(3, &[]), false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("auth-refactor")),
        "extra separator whitespace must not become part of the name"
    );
}

/// #5773: the picker can ask for isolation, and the request survives the name
/// parse.
///
/// Why: bare `tm` is the default human launch surface, and it had no way to
/// express what `tm launch --worktree` expresses — the wire body it built
/// carried no `worktree` key, so ADR-0037's `#[serde(default)]` decoded
/// `false` and every picker launch landed in the main checkout. An operator
/// who genuinely wants an isolated session (a long refactor, a risky rebase)
/// had to remember a different command.
///
/// FAILS BEFORE THIS CHANGE: `PickerDecision::LaunchNew` carried a name and
/// nothing else, so there was no isolation to assert.
#[test]
fn guided_picker_n_requests_a_worktree() {
    let sessions = picker_fixture(3, &[]);
    let isolated = |name: Option<&str>| {
        PickerDecision::LaunchNew(
            name.map_or_else(LaunchNewRequest::unnamed, LaunchNewRequest::named)
                .with_isolation(LaunchIsolation::OwnWorktree),
        )
    };
    // Trailing (the `tm launch --worktree` habit) and leading (the shell
    // habit) both work, and neither leaves the flag in the name.
    assert_eq!(
        parse_picker_choice("n auth-refactor --worktree", &sessions, false),
        isolated(Some("auth-refactor"))
    );
    assert_eq!(
        parse_picker_choice("n --worktree auth-refactor", &sessions, false),
        isolated(Some("auth-refactor"))
    );
    // The flag alone is an unnamed isolated launch.
    assert_eq!(
        parse_picker_choice("n --worktree", &sessions, false),
        isolated(None)
    );
    // And nothing about the default path moves: no flag, no request.
    assert_eq!(
        parse_picker_choice("n auth-refactor", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("auth-refactor")),
        "an unflagged launch must still carry no isolation request"
    );
}

/// #4965 round 2: the `n` grammar is BOUNDED — `strip_prefix(['n','N'])` made
/// every n-initial word a real, unconfirmed spawn. The menu line itself says
/// "launch new session", so an operator typing `new` got a cloned, spawned,
/// attached session named `tm-ew-NN`; `n` is also this tool's own "no" answer
/// in the `[y/N]` delete confirm. The token must be exactly `n`, and a name
/// requires a separator.
///
/// FAILS BEFORE THIS CHANGE: every assertion in the first block returned
/// `LaunchNew(Some(...))`.
#[test]
fn guided_picker_n_grammar_is_bounded() {
    let sessions = picker_fixture(3, &[]);
    for input in ["new", "no", "nn", "n1", "nauth", "N0", "note", "next"] {
        assert_eq!(
            parse_picker_choice(input, &sessions, false),
            PickerDecision::Unrecognised,
            "{input:?} must not spawn a session"
        );
    }
    // The exact token, with or without a whitespace-only remainder, still
    // launches unnamed.
    for input in ["n", "N", "n ", "  n  ", "n\t\n"] {
        assert_eq!(
            parse_picker_choice(input, &sessions, false),
            PickerDecision::LaunchNew(LaunchNewRequest::unnamed()),
            "{input:?} is the bare launch-new alias"
        );
    }
    // And a separated name is still accepted.
    assert_eq!(
        parse_picker_choice("n auth-refactor", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("auth-refactor"))
    );
}

/// #4965 round 2: the name is kebab-cased in the PICKER, before it is sent.
///
/// Why: the daemon's `resolve_session_name` runs a `name_hint` through
/// `leaf_slug_from_dir`, whose `Path::file_name()` step drops everything
/// before the last `/` — so `n feature/auth` and `n hotfix/auth` both used to
/// produce `tm-auth-NN`, defeating the point of naming them. And a name that
/// sanitizes to nothing fell back to the daemon's shared `local` leaf,
/// silently producing `tm-local-NN`.
///
/// FAILS BEFORE THIS CHANGE: `n feature/auth` yielded the raw
/// `Some("feature/auth")`, which the daemon then collapsed to `auth`; `n !!!`
/// yielded `Some("!!!")` and spawned.
#[test]
fn guided_picker_n_sanitizes_the_name_cli_side() {
    let sessions = picker_fixture(3, &[]);
    assert_eq!(
        parse_picker_choice("n My Auth Fix!", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("my-auth-fix")),
        "a multi-word name must arrive kebab-cased"
    );
    assert_eq!(
        parse_picker_choice("n feature/auth", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("feature-auth")),
        "the path-like segment must SURVIVE — the daemon's file_name() would drop it"
    );
    assert_eq!(
        parse_picker_choice("n hotfix/auth", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::named("hotfix-auth")),
        "and must stay distinct from feature/auth"
    );
    // Unusable names refuse rather than spawning under a fallback leaf.
    assert_eq!(
        parse_picker_choice("n !!!", &sessions, false),
        PickerDecision::UnusableName("!!!".to_string())
    );
    assert_eq!(
        parse_picker_choice("n ---", &sessions, false),
        PickerDecision::UnusableName("---".to_string())
    );
}

#[test]
fn guided_picker_n_does_not_shadow_other_commands() {
    // #4965 is purely additive: adding the `n` command must not swallow any
    // existing token, and none of them may swallow `n`. Every case here is a
    // command that already worked before `n` existed.
    let sessions = picker_fixture(3, &[]);
    assert_eq!(
        parse_picker_choice("ls", &sessions, false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("list", &sessions, false),
        PickerDecision::ListSessions
    );
    assert_eq!(
        parse_picker_choice("d2", &sessions, false),
        PickerDecision::Delete(1)
    );
    assert_eq!(
        parse_picker_choice("r1 tm-renamed", &sessions, false),
        PickerDecision::Rename(0, "tm-renamed".to_string())
    );
    assert_eq!(
        parse_picker_choice("q", &sessions, false),
        PickerDecision::Quit
    );
    assert_eq!(
        parse_picker_choice("2", &sessions, false),
        PickerDecision::Resume(1)
    );
    assert_eq!(
        parse_picker_choice("4", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
    // Bare Enter still resolves against position 0, never the new `n` branch.
    assert_eq!(
        parse_picker_choice("", &sessions, false),
        PickerDecision::Resume(0)
    );
    // And the reverse direction: `n` is not shadowed by any of them.
    assert_eq!(
        parse_picker_choice("n", &sessions, false),
        PickerDecision::LaunchNew(LaunchNewRequest::unnamed())
    );
}

// ── tty_gate ──────────────────────────────────────────────────────────────────

#[test]
fn guided_non_tty_gate_returns_false_skips_stdin() {
    // Why: when is_tty=false the function must return false so the caller
    // returns Ok(()) without ever reading from stdin — the core of AC-7.
    // This test exercises the non-TTY branch without any live stdin.
    let result = tty_gate(false, "owner/repo", &PathBuf::from("/ws/owner/repo"), &[]);
    assert!(
        !result,
        "non-TTY gate must return false (no picker) for empty sessions"
    );
}

#[test]
fn guided_tty_gate_returns_true_for_tty() {
    // Why: when is_tty=true the function must return true so the caller
    // proceeds to run_tty_picker.
    let result = tty_gate(true, "owner/repo", &PathBuf::from("/ws/owner/repo"), &[]);
    assert!(
        result,
        "TTY gate must return true so caller runs the picker"
    );
}

#[test]
fn guided_non_tty_gate_returns_false_with_sessions() {
    // Why: the non-TTY branch must work even when sessions are present —
    // ensuring the hint path handles the session list safely.
    let sessions = vec![make_session("tm-api-1", "running", None)];
    let result = tty_gate(false, "owner/repo", &PathBuf::from("/ws"), &sessions);
    assert!(
        !result,
        "non-TTY gate must return false regardless of session count"
    );
}

// ── derive_project ────────────────────────────────────────────────────────────

#[test]
fn guided_derive_project_returns_none_for_non_git_dir() {
    // Why: a plain temp directory (not a git repo) should not yield a project.
    // What: derive_project(temp_dir) must return None.
    let tmp = std::env::temp_dir();
    let non_git = tmp.join("trusty_test_non_git_dir_1705");
    std::fs::create_dir_all(&non_git).ok();
    let result = derive_project(&non_git);
    assert!(
        result.is_none(),
        "expected None for non-git dir, got {result:?}"
    );
}

#[test]
fn guided_derive_project_rejects_non_github_remote() {
    // Why: if the origin is not a GitHub URL, derive_project must return None
    // so the live-checkout guard fires downstream.
    let tmp = tempdir_with_name("trusty_test_non_github_remote_1705");
    let ok = git_init_quiet(&tmp);
    if !ok {
        return; // git unavailable
    }
    git_remote_add(&tmp, "https://gitlab.com/owner/repo.git");
    let result = derive_project(&tmp);
    assert!(
        result.is_none(),
        "expected None for non-GitHub remote (gitlab), got {result:?}"
    );
}

#[test]
fn guided_derive_project_accepts_github_https_remote() {
    // Why: a valid HTTPS GitHub remote must parse correctly and return the
    // expected source_id, a non-empty workspace path, and the git root.
    let tmp = tempdir_with_name("trusty_test_github_https_1705");
    let ok = git_init_with_commit(&tmp);
    if !ok {
        return;
    }
    git_remote_add(&tmp, "https://github.com/owner/my-repo.git");
    let result = derive_project(&tmp);
    match result {
        Some((source_id, workspace, git_root)) => {
            assert_eq!(source_id, "owner/my-repo");
            assert!(
                !workspace.as_os_str().is_empty(),
                "workspace must be non-empty"
            );
            // workspace must be the managed clone path, not the live checkout
            assert_ne!(workspace, tmp, "workspace must differ from live checkout");
            // git_root must resolve to tmp (the repo root). On macOS /var is a
            // symlink to /private/var; git resolves the canonical path, so compare
            // canonicalized forms.
            let canonical_root = git_root.canonicalize().unwrap_or(git_root);
            let canonical_tmp = tmp.canonicalize().unwrap_or(tmp.clone());
            assert_eq!(
                canonical_root, canonical_tmp,
                "git_root must be the repo root"
            );
        }
        None => panic!("expected Some for GitHub HTTPS remote, got None"),
    }
}

#[test]
fn guided_derive_project_accepts_github_ssh_remote() {
    // Why: SSH-style GitHub remotes (`git@github.com:owner/repo.git`) must be
    // detected in the same way as HTTPS remotes.
    let tmp = tempdir_with_name("trusty_test_github_ssh_1705");
    let ok = git_init_with_commit(&tmp);
    if !ok {
        return;
    }
    git_remote_add(&tmp, "git@github.com:owner/my-repo.git");
    let result = derive_project(&tmp);
    match result {
        Some((source_id, _workspace, _git_root)) => {
            assert_eq!(source_id, "owner/my-repo");
        }
        None => panic!("expected Some for GitHub SSH remote, got None"),
    }
}

#[test]
fn guided_derive_project_returns_some_from_subdir() {
    // Why: derive_project must work when called from a subdirectory of a git
    // repo, and the returned git_root must be the repo root (not the subdir)
    // so that `launch_new_session_and_attach` passes the git root as repo_url
    // and the daemon finds .git, sets source_id correctly (#1705 LOW fix).
    // The subdir here is TRACKED (committed) — an untracked ancestor subdir is
    // deliberately rejected as of #2534 (see the dedicated test below).
    let tmp = tempdir_with_name("trusty_test_subdir_1705");
    let ok = git_init_with_commit(&tmp);
    if !ok {
        return;
    }
    git_remote_add(&tmp, "https://github.com/owner/my-repo.git");

    // Create a nested subdirectory, TRACK it, then call derive_project from it.
    let subdir = tmp.join("src").join("lib");
    std::fs::create_dir_all(&subdir).unwrap();
    git_track_dir(&tmp, "src/lib");

    let result = derive_project(&subdir);
    match result {
        Some((source_id, _workspace, git_root)) => {
            assert_eq!(source_id, "owner/my-repo");
            // git_root must be the repo root (tmp), NOT the subdir. On macOS
            // /var is a symlink to /private/var; compare canonical forms.
            let canonical_root = git_root.canonicalize().unwrap_or(git_root);
            let canonical_tmp = tmp.canonicalize().unwrap_or(tmp.clone());
            assert_eq!(
                canonical_root, canonical_tmp,
                "git_root from subdir must be repo root, not the nested dir"
            );
        }
        None => panic!("expected Some when calling derive_project from a subdir"),
    }
}

// ── Ancestor-repo trust guard (#2534) ─────────────────────────────────────────

#[test]
fn guided_ls_tree_reports_tracked_dir_true_for_named_entry() {
    // Why: git prints the queried path (one line) when it names a tracked tree.
    assert!(ls_tree_reports_tracked_dir("CTO\n"));
    assert!(ls_tree_reports_tracked_dir("src/lib\n"));
}

#[test]
fn guided_ls_tree_reports_tracked_dir_false_for_empty() {
    // Why: an untracked (or case-mismatched) path yields empty stdout — the
    // exact discriminator for the APFS `cto` vs tracked `CTO` collision (#2534).
    assert!(!ls_tree_reports_tracked_dir(""));
}

#[test]
fn guided_ls_tree_reports_tracked_dir_false_for_blank_lines() {
    // Why: whitespace-only output must not be mistaken for a tracked entry.
    assert!(!ls_tree_reports_tracked_dir("\n  \n\t\n"));
}

#[test]
fn guided_untracked_ancestor_message_names_root() {
    // Why: the operator must see WHICH enclosing repo was declined.
    let msg = untracked_ancestor_message(std::path::Path::new("/Users/example/Acme-Labs"));
    assert!(
        msg.contains("/Users/example/Acme-Labs"),
        "message must name the enclosing git root: {msg}"
    );
    assert!(
        msg.contains("not part of it"),
        "message must explain the untracked-ancestor reason: {msg}"
    );
}

#[test]
fn guided_untracked_ancestor_message_does_not_claim_launch() {
    // Why: the whole point is that we did NOT launch the ancestor project.
    let msg = untracked_ancestor_message(std::path::Path::new("/repo"));
    assert!(
        msg.contains("not launching that project"),
        "message must state the project was not launched: {msg}"
    );
}

#[test]
fn guided_classify_cwd_not_git_for_plain_dir() {
    // Why: a directory outside any git working tree is NotGit.
    let tmp = tempdir_with_name("trusty_test_classify_plain_2534");
    // Skip if the temp dir happens to be inside a git tree (dev machines vary).
    if find_git_root_via_cli(&tmp).is_some() {
        return;
    }
    assert!(matches!(classify_cwd_project(&tmp), CwdProject::NotGit));
}

#[test]
fn guided_classify_cwd_usable_for_repo_root() {
    // Why: the top-level case is trusted unconditionally — behavior unchanged.
    let tmp = tempdir_with_name("trusty_test_classify_root_2534");
    if !git_init_with_commit(&tmp) {
        return;
    }
    let canonical = tmp.canonicalize().unwrap_or_else(|_| tmp.clone());
    match classify_cwd_project(&canonical) {
        CwdProject::Usable(root) => {
            let root = root.canonicalize().unwrap_or(root);
            assert_eq!(root, canonical, "repo root must classify as Usable(root)");
        }
        _ => panic!("repo root must be Usable"),
    }
}

#[test]
fn guided_classify_cwd_usable_for_tracked_subdir() {
    // Why: a committed subdirectory genuinely belongs to the repo — Usable.
    let tmp = tempdir_with_name("trusty_test_classify_tracked_2534");
    if !git_init_with_commit(&tmp) {
        return;
    }
    git_track_dir(&tmp, "src/lib");
    let subdir = tmp.join("src").join("lib");
    match classify_cwd_project(&subdir) {
        CwdProject::Usable(_) => {}
        _ => panic!("tracked subdir must be Usable"),
    }
}

#[test]
fn guided_classify_cwd_untracked_for_uncommitted_subdir() {
    // Why: the core #2534 regression — a directory that physically exists inside
    // a repo's working tree but is NOT in its tracked tree (the same shape as the
    // APFS `~/Acme-Labs/cto` case-fold collision) must be UntrackedInsideAncestor,
    // NOT trusted as part of the enclosing repo.
    let tmp = tempdir_with_name("trusty_test_classify_untracked_2534");
    if !git_init_with_commit(&tmp) {
        return;
    }
    // Create a subdir but never `git add` it → not in HEAD's tree.
    let untracked = tmp.join("notes");
    std::fs::create_dir_all(&untracked).unwrap();
    match classify_cwd_project(&untracked) {
        CwdProject::UntrackedInsideAncestor(_) => {}
        CwdProject::Usable(_) => {
            panic!("untracked subdir must NOT be trusted as part of the ancestor repo")
        }
        CwdProject::NotGit => panic!("subdir is inside a git tree — must not be NotGit"),
    }
}

#[test]
fn guided_derive_project_returns_none_for_untracked_ancestor_subdir() {
    // Why: the end-to-end #2534 guarantee — bare `tm` from an untracked directory
    // nested inside a GitHub repo must NOT resolve to that ancestor's project.
    let tmp = tempdir_with_name("trusty_test_derive_untracked_2534");
    if !git_init_with_commit(&tmp) {
        return;
    }
    git_remote_add(&tmp, "https://github.com/owner/my-repo.git");
    let untracked = tmp.join("notes");
    std::fs::create_dir_all(&untracked).unwrap();
    assert!(
        derive_project(&untracked).is_none(),
        "derive_project must return None for an untracked ancestor subdir"
    );
}

// ── #2542: own-repo-wins (cwd's own `.git` beats an ancestor's) ───────────────

#[test]
fn guided_cwd_owns_git_entry_true_for_dir() {
    // Why: a `.git` DIRECTORY is the normal repository marker.
    let tmp = tempdir_with_name("trusty_test_owns_git_dir_2542");
    std::fs::create_dir_all(tmp.join(".git")).unwrap();
    assert!(cwd_owns_git_entry(&tmp));
}

#[test]
fn guided_cwd_owns_git_entry_true_for_pointer_file() {
    // Why: a `.git` FILE is a linked-worktree / submodule gitlink — still a
    // working-tree root. Even a dangling pointer (target moved by a rescue)
    // means "this dir is its own repo", so it must count as owned.
    let tmp = tempdir_with_name("trusty_test_owns_git_file_2542");
    std::fs::write(tmp.join(".git"), b"gitdir: ./moved-away\n").unwrap();
    assert!(cwd_owns_git_entry(&tmp));
}

#[test]
fn guided_cwd_owns_git_entry_false_for_dotgit_prefixed_sibling() {
    // Why: the exact-name guarantee — a `.git`-PREFIXED sibling such as
    // `.git.hotstats-backup-20260713` (a preserved gitdir from a rescue) is NOT
    // a repo marker. A `starts_with(".git")`/glob test would be the bug.
    let tmp = tempdir_with_name("trusty_test_owns_git_prefixed_2542");
    std::fs::create_dir_all(tmp.join(".git.hotstats-backup-20260713")).unwrap();
    assert!(
        !cwd_owns_git_entry(&tmp),
        "a `.git`-prefixed sibling must NOT be treated as owning a repo"
    );
}

#[test]
fn guided_cwd_owns_git_entry_false_when_absent() {
    // Why: a plain directory owns no repo.
    let tmp = tempdir_with_name("trusty_test_owns_git_absent_2542");
    assert!(!cwd_owns_git_entry(&tmp));
}

#[test]
fn guided_classify_cwd_own_git_wins_over_ancestor() {
    // Why: the #2542 differential. `cwd` owns a `.git` entry that is present but
    // transiently INVALID (an empty, partially-reconstructed gitdir — the exact
    // shape a concurrent `git` rescue leaves). `git rev-parse --show-toplevel`
    // walks PAST it up to the enclosing `outer` repo (asserted below), so the
    // pre-fix code classified this as `UntrackedInsideAncestor(outer)` and bare
    // `tm` wrongly reported "inside another repository's working tree". Own-repo
    // -wins must classify it as `Usable(cwd)` — its OWN repo, never the ancestor.
    let outer = tempdir_with_name("trusty_test_own_git_wins_2542");
    if !git_init_with_commit(&outer) {
        return; // git unavailable — skip
    }
    let inner = outer.join("inner");
    std::fs::create_dir_all(inner.join(".git")).unwrap(); // present-but-invalid gitdir

    // Precondition: git's upward walk skips the invalid `inner/.git` and lands
    // on `outer` — the exact behavior the fast-path overrides.
    if let Some(walked) = find_git_root_via_cli(&inner) {
        let walked = walked.canonicalize().unwrap_or(walked);
        let outer_c = outer.canonicalize().unwrap_or_else(|_| outer.clone());
        assert_eq!(
            walked, outer_c,
            "precondition: git walks up to the ancestor"
        );
    }

    match classify_cwd_project(&inner) {
        CwdProject::Usable(root) => {
            let root = root.canonicalize().unwrap_or(root);
            let inner_c = inner.canonicalize().unwrap_or_else(|_| inner.clone());
            assert_eq!(
                root, inner_c,
                "must resolve to cwd's OWN repo, not the ancestor"
            );
        }
        other => panic!("cwd owning a `.git` must be Usable(cwd), got {other:?}"),
    }
}

#[test]
fn guided_classify_cwd_own_git_ignores_dotgit_prefixed_sibling() {
    // Why: task guarantee (a)+(b) — an inner repo with a `.git`-suffixed sibling
    // dir in its ancestor resolves to ITSELF, never the sibling or the ancestor.
    let outer = tempdir_with_name("trusty_test_own_git_sibling_2542");
    if !git_init_with_commit(&outer) {
        return;
    }
    // A `.git`-prefixed backup sibling in the ancestor — must be inert.
    std::fs::create_dir_all(outer.join(".git.backup-20260713")).unwrap();
    let inner = outer.join("inner");
    std::fs::create_dir_all(inner.join(".git")).unwrap();
    match classify_cwd_project(&inner) {
        CwdProject::Usable(root) => {
            let root = root.canonicalize().unwrap_or(root);
            let inner_c = inner.canonicalize().unwrap_or_else(|_| inner.clone());
            assert_eq!(root, inner_c);
        }
        other => panic!("inner repo must be Usable(inner), got {other:?}"),
    }
}

#[test]
fn guided_classify_cwd_own_git_worktree_pointer_file() {
    // Why: a `.git` POINTER FILE (linked worktree / submodule gitlink) is a
    // working-tree root just like a `.git` directory — must be Usable(cwd).
    let outer = tempdir_with_name("trusty_test_own_git_ptr_2542");
    if !git_init_with_commit(&outer) {
        return;
    }
    let inner = outer.join("wt");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join(".git"), b"gitdir: /somewhere/else\n").unwrap();
    match classify_cwd_project(&inner) {
        CwdProject::Usable(root) => {
            let root = root.canonicalize().unwrap_or(root);
            let inner_c = inner.canonicalize().unwrap_or_else(|_| inner.clone());
            assert_eq!(root, inner_c);
        }
        other => panic!("cwd with a `.git` pointer file must be Usable(cwd), got {other:?}"),
    }
}

#[test]
fn guided_classify_cwd_untracked_ancestor_still_refuses_without_own_git() {
    // Why: the #2534 guarantee must survive the #2542 fast-path. An untracked
    // directory that has NO own `.git`, nested in a REAL ancestor repo, must
    // still be `UntrackedInsideAncestor` — the fast-path only fires when cwd
    // owns a `.git`, so this path is unchanged.
    let outer = tempdir_with_name("trusty_test_untracked_still_refuses_2542");
    if !git_init_with_commit(&outer) {
        return;
    }
    let untracked = outer.join("notes");
    std::fs::create_dir_all(&untracked).unwrap();
    assert!(
        !cwd_owns_git_entry(&untracked),
        "precondition: untracked dir owns no `.git`"
    );
    match classify_cwd_project(&untracked) {
        CwdProject::UntrackedInsideAncestor(_) => {}
        other => panic!("#2534 case must still refuse the ancestor, got {other:?}"),
    }
}

/// Local helper: resolve the git working-tree root via the CLI (mirrors the
/// production `find_git_root`) so the NotGit test can skip when a dev machine's
/// temp dir happens to sit inside a git tree.
fn find_git_root_via_cli(dir: &PathBuf) -> Option<PathBuf> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let root = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!root.is_empty()).then(|| PathBuf::from(root))
}

// ── print_project_context / print_non_tty_hint ────────────────────────────────

#[test]
fn guided_print_project_context_does_not_panic_no_sessions() {
    // Why: the display helper must not panic when the session list is empty.
    print_project_context(
        "owner/repo",
        &PathBuf::from("/home/user/repos/owner/repo"),
        &[],
    );
}

#[test]
fn guided_print_project_context_does_not_panic_with_sessions() {
    // Why: the display helper must not panic when optional fields are None.
    let sessions = vec![make_session(
        "tm-frontend-1",
        "running",
        Some("2026-06-25T12:00:00Z"),
    )];
    print_project_context(
        "owner/repo",
        &PathBuf::from("/home/user/repos/owner/repo"),
        &sessions,
    );
}

// ── format_project_context_row (#3741: no `tm:` prefix on picker-adjacent rows) ──

#[test]
fn guided_format_project_context_row_leads_with_index_no_tm_prefix() {
    // Why: pins the exact row text `print_project_context` prints per session
    // (code-critic finding on #3742 — this row still carried the old
    // `tm:   [N] …` prefix after the interactive picker's own rows had
    // already dropped it, so bare-`tm` printed two differently-formatted
    // numbered lists on the same screen).
    let s = make_session("tm-frontend-1", "running", Some("2026-06-25T12:00:00Z"));
    let row = format_project_context_row(0, &s);
    assert_eq!(
        row,
        "[1] tm-frontend-1  state=running  last=2026-06-25T12:00:00Z"
    );
    assert!(!row.starts_with("tm:"), "row must not carry the tm: prefix");
}

#[test]
fn guided_format_project_context_row_missing_activity_uses_em_dash() {
    let s = make_session("tm-api-2", "stopped", None);
    let row = format_project_context_row(4, &s);
    assert_eq!(row, "[5] tm-api-2  state=stopped  last=—");
}

#[test]
fn guided_print_non_tty_hint_does_not_panic_no_sessions() {
    // Why: the non-TTY degradation path must work when there are no sessions.
    print_non_tty_hint("owner/repo", &[]);
}

#[test]
fn guided_print_non_tty_hint_does_not_panic_with_sessions() {
    // Why: the non-TTY hint must print the session name for a resume hint.
    let sessions = vec![make_session("tm-api-2", "stopped", None)];
    print_non_tty_hint("owner/repo", &sessions);
}

// ── fallback_protected in non-git dir ────────────────────────────────────────

#[tokio::test]
async fn guided_fallback_non_git_dir_calls_launch_path() {
    // Why: for a non-git directory, fallback_protected should call launch()
    // which will fail (daemon not running) rather than returning a
    // "live git checkout protected" error.
    let tmp = tempdir_with_name("trusty_test_fallback_nongit_1705");
    let client = reqwest::Client::new();
    let result = run_fallback_default(&client, "http://127.0.0.1:19999", &tmp).await;
    // The function should NOT return the live-checkout protection error.
    if let Err(e) = result {
        let msg = e.to_string();
        assert!(
            !msg.contains("live git checkout"),
            "non-git dir should NOT trigger live-checkout guard; got: {msg}"
        );
    }
}

// ── Test helpers ──────────────────────────────────────────────────────────────

/// Create (or replace) a temp directory with the given name under the OS temp dir.
fn tempdir_with_name(name: &str) -> PathBuf {
    let tmp = std::env::temp_dir().join(name);
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp).ok();
    }
    std::fs::create_dir_all(&tmp).expect("create temp dir");
    tmp
}

/// Run `git init -q` in `dir`. Returns true on success, false if git unavailable.
fn git_init_quiet(dir: &PathBuf) -> bool {
    std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `git init` + minimal identity config + empty initial commit.
/// Returns true on success, false if git is unavailable in this environment.
fn git_init_with_commit(dir: &PathBuf) -> bool {
    if !git_init_quiet(dir) {
        return false;
    }
    // Configure a minimal identity so `git commit` doesn't fail.
    for (k, v) in [("user.email", "test@example.com"), ("user.name", "Test")] {
        std::process::Command::new("git")
            .args(["config", k, v])
            .current_dir(dir)
            .status()
            .ok();
    }
    // Empty initial commit so the repo has a valid HEAD ref.
    std::process::Command::new("git")
        .args(["commit", "--allow-empty", "-m", "init", "-q"])
        .current_dir(dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Add `remote.origin` with the given URL.
fn git_remote_add(dir: &PathBuf, url: &str) {
    std::process::Command::new("git")
        .args(["remote", "add", "origin", url])
        .current_dir(dir)
        .status()
        .ok();
}

/// Create `<repo>/<rel>/.keep`, stage it, and commit so `<rel>` becomes a
/// tracked directory in the repo's HEAD tree. Used to distinguish a genuinely
/// tracked subdir from an untracked ancestor subdir (#2534).
fn git_track_dir(repo: &PathBuf, rel: &str) {
    let dir = repo.join(rel);
    std::fs::create_dir_all(&dir).expect("create tracked subdir");
    std::fs::write(dir.join(".keep"), b"").expect("write .keep");
    std::process::Command::new("git")
        .args(["add", "-A"])
        .current_dir(repo)
        .status()
        .ok();
    std::process::Command::new("git")
        .args(["commit", "-m", "track", "-q"])
        .current_dir(repo)
        .status()
        .ok();
}

/// Construct a minimal `ManagedSessionSummary` for tests.
fn make_session(
    name: &str,
    state: &str,
    last_activity_at: Option<&str>,
) -> trusty_mpm::client::ManagedSessionSummary {
    trusty_mpm::client::ManagedSessionSummary {
        id: format!("{name}-id"),
        name: name.to_string(),
        state: state.to_string(),
        persisted_state: None,
        workspace_path: None,
        repo_url: None,
        branch: None,
        created_at: None,
        last_activity_at: last_activity_at.map(str::to_owned),
        pending_decision: None,
        proposed_default: None,
        source_id: None,
        task: None,
        cwd: None,
        conversation_lost: None,
        claude_session_id: None,
        deliverable_id: None,
        pane_id: None,
        injection_status: None,
        unresumable: false,
        stale_assets: false,
        stale_assets_unchecked: false,
        sandbox_not_enforcing: None,
        attached: false,
        slot: 0,
        deleted: false,
        auto_resume_parked: None,
        kind: None,
        parent_session_id: None,
        search_index_warning: None,
    }
}

/// Construct a `ManagedSessionSummary` with a DISPLAYED `state` that diverges
/// from the daemon's `persisted_state` (#3531) — the exact zombie shape the
/// #3302 display-reconciliation can produce: an `active`/`provisioning`
/// record whose tmux pane is gone reads `state = "stopped"` for display while
/// `persisted_state` still carries the true, authoritative value.
fn make_session_with_persisted_state(
    name: &str,
    displayed_state: &str,
    persisted_state: &str,
) -> trusty_mpm::client::ManagedSessionSummary {
    trusty_mpm::client::ManagedSessionSummary {
        persisted_state: Some(persisted_state.to_string()),
        ..make_session(name, displayed_state, None)
    }
}

/// Build `count` LIVE sessions with sequential stable slots `1..=count`, for
/// `parse_picker_choice` tests (#3034) — the daemon-assigned numbering the
/// picker resolves typed input against, rather than a recomputed positional
/// index.
///
/// Why: pre-#3034 tests called `parse_picker_choice` with a bare
/// `session_count: usize`; the daemon-numbered rewrite takes the full
/// `&[ManagedSessionSummary]` menu instead, so every test needs a slotted
/// fixture. `unresumable[i]` (when present) flags that session dead, matching
/// the old tests' `&[bool]` parameter.
fn picker_fixture(
    count: usize,
    unresumable: &[bool],
) -> Vec<trusty_mpm::client::ManagedSessionSummary> {
    (0..count)
        .map(|i| {
            let mut s = make_session(&format!("s{}", i + 1), "active", None);
            s.slot = (i + 1) as u32;
            s.unresumable = unresumable.get(i).copied().unwrap_or(false);
            s
        })
        .collect()
}

/// Build a tombstoned (`deleted: true`) row at `slot`, for the #3034
/// slot-resolution tests.
fn deleted_slot(slot: u32) -> trusty_mpm::client::ManagedSessionSummary {
    let mut s = make_session("gone", "deleted", None);
    s.slot = slot;
    s.deleted = true;
    s
}

/// Set `slot` on a `ManagedSessionSummary` fixture and return it, for tests
/// that build a hand-assembled menu with tombstones interspersed among live
/// rows (#3034) rather than using the uniform [`picker_fixture`].
fn at_slot(
    mut s: trusty_mpm::client::ManagedSessionSummary,
    slot: u32,
) -> trusty_mpm::client::ManagedSessionSummary {
    s.slot = slot;
    s
}

// ── needs_restart (#1742) ─────────────────────────────────────────────────────
// `needs_restart` is now state-only: it returns true iff the daemon's /resume
// endpoint can accept the session (Stopped/Errored only). The active-but-tmux-
// absent case is handled by `is_zombie` below.

#[test]
fn guided_resume_needs_restart_stopped() {
    // Why: stopped state means no live runtime; daemon restart is required (#1742).
    // tmux liveness is irrelevant — the daemon makes the decision based on state.
    assert!(needs_restart("stopped"), "stopped state must need restart");
}

#[test]
fn guided_resume_needs_restart_errored() {
    // Why: errored sessions are resumable through the daemon (Stopped|Errored are
    // the only accepted states for /resume); direct attach would fail.
    assert!(needs_restart("errored"), "errored state must need restart");
}

#[test]
fn guided_resume_no_restart_active() {
    // Why: active state — daemon's /resume rejects it with 409; not the restart path.
    // (The active-but-tmux-absent case is caught by is_zombie before we'd POST.)
    assert!(
        !needs_restart("active"),
        "active state must not need daemon restart"
    );
}

#[test]
fn guided_resume_no_restart_provisioning() {
    // Why: provisioning state — daemon is already setting up the session.
    assert!(
        !needs_restart("provisioning"),
        "provisioning must not need restart"
    );
}

#[test]
fn guided_resume_no_restart_decommissioned() {
    // Why: decommissioned sessions have no workspace; /resume returns 409.
    // is_zombie handles the absent-tmux case before we'd attempt a POST.
    assert!(
        !needs_restart("decommissioned"),
        "decommissioned must not need restart"
    );
}

// ── is_zombie (#1742 adversarial follow-up) ───────────────────────────────────
// A zombie is a session whose daemon state is NOT stopped/errored (i.e., active
// or provisioning) but whose tmux session has disappeared. The daemon's /resume
// endpoint would return 409 for these — leading to a permanent dead end. The
// correct recovery is: `tm session stop <id>` then `tm` again.

#[test]
fn guided_resume_is_zombie_active_no_tmux() {
    // Why: active + tmux absent is the canonical zombie case — daemon thinks it's
    // running but tmux is gone. We must bail with an actionable message, not POST.
    assert!(
        is_zombie("active", false),
        "active + no tmux must be detected as zombie"
    );
}

#[test]
fn guided_resume_is_zombie_provisioning_no_tmux() {
    // Why: provisioning + tmux absent is also a zombie (daemon is setting up a
    // session whose tmux vanished). Same actionable bail applies.
    assert!(
        is_zombie("provisioning", false),
        "provisioning + no tmux must be detected as zombie"
    );
}

#[test]
fn guided_resume_not_zombie_stopped_no_tmux() {
    // Why: stopped + no tmux is NOT a zombie — it is the normal restart case where
    // the daemon's /resume will recreate the tmux session. Must not bail.
    assert!(
        !is_zombie("stopped", false),
        "stopped + no tmux is a restart case, not a zombie"
    );
}

#[test]
fn guided_resume_not_zombie_errored_no_tmux() {
    // Why: errored + no tmux is also a restart case, not a zombie.
    assert!(
        !is_zombie("errored", false),
        "errored + no tmux is a restart case, not a zombie"
    );
}

#[test]
fn guided_resume_not_zombie_active_with_tmux() {
    // Why: active + tmux live is the happy-path attach case — no zombie, no restart.
    assert!(
        !is_zombie("active", true),
        "active + live tmux is the normal attach path, not a zombie"
    );
}

// ── plan_resume (#2001 zombie auto-reconcile) ─────────────────────────────────
// `plan_resume` is the pure branch-selection seam that drives resume_guided_session.
// It composes is_zombie + needs_restart into the three concrete actions the I/O
// driver takes. The zombie case must now select ReconcileThenRestart (auto-stop
// then restart) rather than bailing — the operator does nothing.

#[test]
fn guided_resume_plan_active_live_tmux_attaches() {
    // Why: active state with a live tmux pane AND a live runtime is the happy
    // path — attach directly, no daemon round-trip, no stop, no resume. #3873
    // added `runtime_live`; this case MUST keep attaching when it is true, or a
    // genuinely-running agent would get its pane killed and restarted.
    assert_eq!(
        plan_resume(
            "active", /* tmux_live */ true, /* runtime_live */ true
        ),
        ResumeAction::Attach,
        "active + live tmux + live runtime must attach directly"
    );
}

#[test]
fn guided_resume_plan_active_live_tmux_dead_runtime_reconciles_then_restarts() {
    // Why (#3873): the reported defect. The daemon record says `active` and the
    // tmux SESSION exists, but the inner `claude` has exited and the pane fell
    // back to a bare login shell. `tmux_live` cannot see that difference, so the
    // plan used to be `Attach` — bare `tm` switched the operator into an idle
    // shell and did nothing useful, forcing a second `tm` from inside that pane
    // to actually get a runtime back. The recovery is the SAME auto-stop-then-
    // restart the tmux-gone zombie already uses, so invocation #1 does the whole
    // job.
    assert_eq!(
        plan_resume(
            "active", /* tmux_live */ true, /* runtime_live */ false
        ),
        ResumeAction::ReconcileThenRestart
    );
}

#[test]
fn guided_resume_plan_provisioning_live_tmux_dead_runtime_reconciles_then_restarts() {
    // Why (#3873): `provisioning` is the other non-terminal, non-restartable
    // state that reaches the Attach branch, and a provisioning session whose
    // runtime died is just as unusable as an active one. Pins that the fix keys
    // off the same `!needs_restart` family rather than a hard-coded "active".
    assert_eq!(
        plan_resume(
            "provisioning",
            /* tmux_live */ true,
            /* runtime_live */ false
        ),
        ResumeAction::ReconcileThenRestart,
        "provisioning + live tmux + dead runtime must reconcile then restart"
    );
}

#[test]
fn guided_resume_plan_stopped_live_tmux_dead_runtime_still_plain_restarts() {
    // Why (#3873 branch ordering): a Stopped record's pane is an idle shell too,
    // so it also reports `runtime_live = false`. It must KEEP taking the plain
    // `Restart` path — `/resume` already accepts Stopped, and routing it through
    // `ReconcileThenRestart` would add a pointless `/runtime-stop` round-trip
    // against a record that is already stopped. Guards that the new gate sits
    // BELOW `needs_restart`, not above it.
    assert_eq!(
        plan_resume(
            "stopped", /* tmux_live */ true, /* runtime_live */ false
        ),
        ResumeAction::Restart,
        "stopped + dead runtime must still take the plain Restart path"
    );
}

#[test]
fn plan_resume_refuses_terminal_states_even_with_dead_runtime() {
    // Why (#3873): the terminal tombstone refusal must stay FIRST. A
    // decommissioned/deleted record whose pane is an idle shell must never be
    // resurrected through the new dead-runtime reconcile path.
    for state in ["deleted", "decommissioned"] {
        assert_eq!(
            plan_resume(
                state, /* tmux_live */ true, /* runtime_live */ false
            ),
            ResumeAction::Terminal,
            "{state} + dead runtime must still be refused as Terminal"
        );
    }
}

#[test]
fn session_runtime_live_assumes_live_for_blank_session_name() {
    // Why (#3873 fail-open contract): `runtime_live = false` now drives a
    // `/runtime-stop` whose `kill_session` destroys the WHOLE tmux session. A
    // blank session name gives us NO evidence either way, so it must assume live
    // and preserve the pre-#3873 Attach behavior. Pure: takes the early return
    // before any tmux shell-out.
    assert!(
        session_runtime_live_with_bin("tmux", ""),
        "an empty session name must fail OPEN (assume the runtime is live)"
    );
    assert!(
        session_runtime_live_with_bin("tmux", "   "),
        "a whitespace-only session name is no evidence either — must fail OPEN"
    );
}

// ── parse_pane_probes (#3873) ────────────────────────────────────────────────
// Rows come from `tmux list-panes -s -t <session> -F
// '#{session_name}\t#{pane_current_command}\t#{pane_pid}'`. Anything this seam
// cannot fully adjudicate must return None, which the caller treats as fail-open
// — because the only thing a `false` verdict can cause here is a session kill.

#[test]
fn parse_pane_probes_reads_every_pane() {
    // Why (#3873): the happy shape — one row per pane, all three fields present.
    let panes = parse_pane_probes("tm-ledger-01\tzsh\t41234\ntm-ledger-01\tclaude\t41999\n")
        .expect("a well-formed two-pane listing must parse");
    assert_eq!(panes.len(), 2, "both panes must be returned");
    assert_eq!(panes[0].session_name, "tm-ledger-01");
    assert_eq!(panes[0].pane_current_command, "zsh");
    assert_eq!(panes[0].pane_pid, Some(41234));
    assert_eq!(panes[1].pane_current_command, "claude");
    assert_eq!(panes[1].pane_pid, Some(41999));
}

#[test]
fn parse_pane_probes_rejects_non_numeric_pid() {
    // Why (#3873 round 2, code-critic MEDIUM): this is THE regression this
    // parse tightening exists to prevent. A non-numeric pid used to degrade to
    // `pane_pid: None`; `ProcessTreeProbe::has_live_child(None)` returns `false`,
    // so the documented two-gate check silently collapsed to `is_idle_shell`
    // alone and an unparseable row could satisfy the destructive dead-runtime
    // branch on the strength of the command word by itself. `None → false` is
    // correct calibration for the DAEMON, whose reconcile is non-destructive
    // (#2023 A: record flips, pane survives); the CLI reuses that same gate to
    // drive a `kill_session`, so it must be STRICTER than the daemon, not equal.
    assert_eq!(
        parse_pane_probes("tm-ledger-01\tzsh\tnotanumber\n"),
        None,
        "a non-numeric pid must read as CANNOT DETERMINE (None), never as a \
         one-gate dead verdict"
    );
}

#[test]
fn parse_pane_probes_rejects_missing_pid() {
    // Why (#3873 round 2): same MEDIUM, short-row variant — a row that stops
    // after the command word leaves the child gate with nothing to inspect.
    assert_eq!(
        parse_pane_probes("tm-ledger-01\tzsh\n"),
        None,
        "a row missing the pid column must yield None"
    );
}

#[test]
fn parse_pane_probes_rejects_smeared_row() {
    // Why (#3873): the #1813 composite-key shape that broke the daemon's own
    // `list-panes -a` enumeration — the whole row collapsed into one field. The
    // TAB delimiter makes it unparseable rather than silently mis-columned.
    assert_eq!(
        parse_pane_probes("tm-ledger-01_zsh_41234\n"),
        None,
        "a smeared single-field row must yield None, never a guessed split"
    );
}

#[test]
fn parse_pane_probes_rejects_extra_fields() {
    // Why (#3873): more columns than the format asked for means the reply is not
    // the shape we requested — refuse rather than guess which column is which.
    assert_eq!(
        parse_pane_probes("tm-ledger-01\tzsh\t41234\textra\n"),
        None,
        "an over-long row must yield None"
    );
}

#[test]
fn parse_pane_probes_rejects_empty_or_blank_listing() {
    // Why (#3873): an empty listing means tmux told us nothing. It must NOT read
    // as "no live panes, therefore dead" — that is exactly the fail-closed shape
    // that would kill a session on a failed query.
    assert_eq!(parse_pane_probes(""), None, "empty output must yield None");
    assert_eq!(
        parse_pane_probes("   \n\n"),
        None,
        "whitespace-only output must yield None"
    );
}

#[test]
fn parse_pane_probes_rejects_empty_command_field() {
    // Why (#3873): the other half of the #1813 shape — `pane_current_command`
    // came back EMPTY. An empty command must never be handed to `is_idle_shell`.
    assert_eq!(
        parse_pane_probes("tm-ledger-01\t\t41234\n"),
        None,
        "an empty command field must yield None"
    );
}

// ── panes_prove_session_dead (#3873 rounds 2–3 / #2463) ──────────────────
// The single predicate between a parsed tmux listing and a `kill_session`. It is
// phrased as "prove DEAD", so every uncertain input must fall out as `false`.
// `AlwaysIdleProbe` isolates the command-word gate from the real process tree.

#[test]
fn panes_prove_session_dead_when_every_pane_is_a_bare_shell() {
    // Why (#3873): the actual defect shape, and the ONLY configuration allowed to
    // reach the destructive reconcile branch.
    let panes = parse_pane_probes("tm-ledger-01\tzsh\t41234\ntm-ledger-01\tbash\t41999\n")
        .expect("listing must parse");
    assert!(
        panes_prove_session_dead("tm-ledger-01", &panes, &AlwaysIdleProbe),
        "a session whose every pane is a bare shell must be proven dead"
    );
}

#[test]
fn panes_prove_session_dead_refuses_when_a_sibling_pane_is_live() {
    // Why (#2463): a manually-split managed session can have an idle pane
    // alongside a live agent pane. Convicting on the idle one would kill the live
    // agent with it. `claude` is not an idle shell, so the session is not dead.
    let panes = parse_pane_probes("tm-ledger-01\tzsh\t41234\ntm-ledger-01\tclaude\t41999\n")
        .expect("listing must parse");
    assert!(
        !panes_prove_session_dead("tm-ledger-01", &panes, &AlwaysIdleProbe),
        "a sibling pane still running the agent must block the dead verdict"
    );
}

#[test]
fn panes_prove_session_dead_refuses_a_prefix_matched_listing() {
    // Why (#3873 round 3, code-critic MEDIUM): THE case the membership check
    // exists for, and it is reachable rather than hypothetical. tmux
    // PREFIX-MATCHES session targets: with only `tm-ledger-01` alive,
    // `has-session -t tm-ledger` succeeds and `list-panes -s -t tm-ledger` returns
    // `tm-ledger-01`'s panes. A record named `tm-ledger` would then be handed a
    // well-formed listing describing a DIFFERENT, live session. Without the
    // membership check, `session_has_live_pane`'s filter matches nothing, reports
    // `false` ("no live pane"), and that reads as "dead" — and the `kill_session`
    // that follows prefix-matches onto that same live session. Deleting the check
    // in `panes_prove_session_dead` must turn this test RED.
    let panes = parse_pane_probes("tm-ledger-01\tzsh\t41234\n").expect("listing must parse");
    assert!(
        !panes_prove_session_dead("tm-ledger", &panes, &AlwaysIdleProbe),
        "a prefix-matched listing describes ANOTHER session — it must never \
         convict ours, whose own panes we have not actually seen"
    );
}

#[test]
fn panes_prove_session_dead_refuses_a_wholly_foreign_listing() {
    // Why (#3873 round 3): the general form of the same hazard — whatever the
    // cause (prefix match, a renamed session, a racing kill), a listing with no
    // pane attributable to the session we asked about tells us NOTHING about it,
    // and "nothing" must never be convicted as "dead".
    let panes = parse_pane_probes("tm-other-99\tzsh\t41234\n").expect("listing must parse");
    assert!(
        !panes_prove_session_dead("tm-ledger-01", &panes, &AlwaysIdleProbe),
        "a listing belonging entirely to another session must not prove ours dead"
    );
}

#[test]
fn panes_prove_session_dead_ignores_foreign_rows_beside_our_own() {
    // Why (#3873 round 3): the membership check must not over-correct into
    // "any foreign row blocks the verdict" — our own panes, when present, are
    // still the ones that decide. A foreign LIVE pane must not rescue a session
    // whose own panes are all idle shells.
    let panes = parse_pane_probes("tm-other-99\tclaude\t41000\ntm-ledger-01\tzsh\t41234\n")
        .expect("listing must parse");
    assert!(
        panes_prove_session_dead("tm-ledger-01", &panes, &AlwaysIdleProbe),
        "our own idle pane decides; a live pane in an unrelated session is not ours"
    );
}

#[test]
fn guided_resume_plan_stopped_restarts() {
    // Why: stopped state must go straight to the daemon /resume restart path —
    // NOT reconcile (there is nothing to stop) and NOT a bare attach.
    assert_eq!(
        plan_resume(
            "stopped", /* tmux_live */ false, /* runtime_live */ true
        ),
        ResumeAction::Restart,
        "stopped must select the plain Restart path"
    );
}

#[test]
fn guided_resume_plan_errored_restarts() {
    // Why: errored is resumable via /resume just like stopped.
    assert_eq!(
        plan_resume(
            "errored", /* tmux_live */ false, /* runtime_live */ true
        ),
        ResumeAction::Restart,
        "errored must select the plain Restart path"
    );
}

#[test]
fn guided_resume_plan_active_no_tmux_reconciles_then_restarts() {
    // Why (#2001): the canonical zombie — daemon says active but tmux is gone. The
    // fix is to auto-stop (reset the record to Stopped) THEN restart, so the plan
    // must be ReconcileThenRestart, not a bail and not a plain Restart (a bare
    // /resume would 409 because the record is still active).
    assert_eq!(
        plan_resume(
            "active", /* tmux_live */ false, /* runtime_live */ true
        ),
        ResumeAction::ReconcileThenRestart,
        "active + no tmux must reconcile (auto-stop) then restart"
    );
}

#[test]
fn guided_resume_plan_provisioning_no_tmux_reconciles_then_restarts() {
    // Why (#2001): provisioning + tmux gone is also a zombie and follows the same
    // auto-stop-then-restart recovery.
    assert_eq!(
        plan_resume(
            "provisioning",
            /* tmux_live */ false,
            /* runtime_live */ true
        ),
        ResumeAction::ReconcileThenRestart,
        "provisioning + no tmux must reconcile then restart"
    );
}

#[test]
fn plan_resume_refuses_terminal_states() {
    // code-critic CRITICAL: a terminal tombstone must NEVER be resumed —
    // neither via the zombie-reconcile path (tmux_live=false, which used to
    // resurrect a Deleted record) NOR via a bare Attach (tmux_live=true, the
    // "force-deleted-while-live" variant). Both must resolve to Terminal.
    for state in ["deleted", "decommissioned"] {
        for tmux_live in [false, true] {
            assert_eq!(
                plan_resume(state, tmux_live, /* runtime_live */ true),
                ResumeAction::Terminal,
                "{state} (tmux_live={tmux_live}) must be refused as Terminal, never resumed"
            );
        }
    }
}

#[test]
fn is_zombie_false_for_terminal_states() {
    // A terminal tombstone with no live tmux must NOT read as a resurrectable
    // zombie (the exact chain that resurrected a Deleted session).
    assert!(!is_zombie("deleted", false), "deleted is never a zombie");
    assert!(
        !is_zombie("decommissioned", false),
        "decommissioned is never a zombie"
    );
}

#[test]
fn guided_resume_plan_stopped_with_stale_tmux_still_restarts() {
    // Why: a stopped record whose stale tmux pane is somehow still alive is NOT a
    // zombie (needs_restart is true) — it takes the plain Restart path (the daemon
    // kills the stale pane). Guards the branch ordering in plan_resume.
    assert_eq!(
        plan_resume(
            "stopped", /* tmux_live */ true, /* runtime_live */ true
        ),
        ResumeAction::Restart,
        "stopped + stale live tmux must still take the Restart path, not reconcile"
    );
}

// ── resume_classification_state / persisted_state (#3531) ────────────────────
// Root cause: #3302 made the list/get endpoints reconcile the DISPLAYED
// `state` against live tmux — an `active`-but-tmux-dead zombie then reads
// `state = "stopped"`, identical to a session that is GENUINELY stopped.
// Classifying off that display value made `is_zombie` unable to tell the two
// apart, so the interactive picker's "restart (stopped)" selection fell
// through to a plain `Restart` that the daemon's `/resume` (validated against
// the REAL persisted state) rejected with a 409. These tests pin the fix:
// classification must always run on `persisted_state`, not `state`.

#[test]
fn resume_classification_state_prefers_persisted_state() {
    // The exact #3531 repro shape: displayed state says "stopped" (tmux is
    // absent, so the list endpoint reconciled it that way), but the daemon's
    // authoritative persisted state is still "active".
    let session = make_session_with_persisted_state("tm-writing-01", "stopped", "active");
    assert_eq!(
        resume_classification_state(&session),
        "active",
        "classification must use persisted_state, not the display-reconciled state"
    );
}

#[test]
fn resume_classification_state_falls_back_to_display_state_when_absent() {
    // An older daemon that predates `persisted_state` sends `None` — fall back
    // to `state` (pre-#3531 behavior), never panic or silently misclassify.
    let session = make_session("tm-legacy-01", "stopped", None);
    assert_eq!(
        resume_classification_state(&session),
        "stopped",
        "must fall back to display state when persisted_state is absent"
    );
}

#[test]
fn guided_resume_plan_resume_prefers_persisted_state_over_display_state() {
    // #3531 end-to-end (still pure): feeding `resume_classification_state`'s
    // output into `plan_resume` for the zombie repro shape must select
    // ReconcileThenRestart, not a plain Restart that would 409 against the
    // daemon's authoritative state.
    let session = make_session_with_persisted_state("tm-writing-01", "stopped", "active");
    let tmux_live = false; // the picker's "(stopped)" label implies tmux is gone
    let action = plan_resume(
        resume_classification_state(&session),
        tmux_live,
        /* runtime_live */ true,
    );
    assert_eq!(
        action,
        ResumeAction::ReconcileThenRestart,
        "a zombie session displayed as 'stopped' but persisted 'active' must \
         reconcile then restart, never a plain Restart that 409s"
    );

    // Sanity check: classifying off the (buggy, pre-#3531) DISPLAY state alone
    // reproduces the reported dead-end — proving this test would have caught
    // the regression.
    assert_eq!(
        plan_resume(&session.state, tmux_live, /* runtime_live */ true),
        ResumeAction::Restart,
        "classifying off the display-reconciled state alone reproduces the bug"
    );
}

// ── is_github_remote (Change 2: SSH alias support) ───────────────────────────

#[test]
fn is_github_remote_accepts_github_com_ssh() {
    // Why: `git@github.com:o/r.git` is the canonical SSH GitHub URL.
    assert!(
        is_github_remote("git@github.com:o/r.git"),
        "github.com SSH must be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_accepts_github_com_https() {
    // Why: `https://github.com/o/r.git` is the canonical HTTPS GitHub URL.
    assert!(
        is_github_remote("https://github.com/o/r.git"),
        "github.com HTTPS must be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_accepts_github_hyphen_alias() {
    // Why: `git@github-acme:acme-labs/aria.git` is the real-world repro
    // case from the issue. Multi-account SSH aliases use `github-<name>`.
    assert!(
        is_github_remote("git@github-acme:acme-labs/aria.git"),
        "github-<alias> SSH remote must be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_accepts_github_alias_ssh_url_style() {
    // Why: `ssh://git@github-work/o/r` uses scheme-URL form with an alias host.
    assert!(
        is_github_remote("ssh://git@github-work/o/r"),
        "ssh:// github-<alias> must be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_accepts_github_underscore_alias() {
    // Why: some operators use underscores in their SSH config host aliases
    // (e.g. `github_personal`). The rule covers `-` and `_` separators.
    assert!(
        is_github_remote("git@github_personal:user/repo.git"),
        "github_<alias> SSH remote must be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_rejects_gitlab() {
    // Why: GitLab URLs must NEVER be treated as GitHub to avoid an unexpected
    // managed-clone redirect for non-GitHub projects.
    assert!(
        !is_github_remote("git@gitlab.com:o/r.git"),
        "gitlab.com must NOT be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_rejects_bitbucket() {
    // Why: Bitbucket is not GitHub; the guard must block it.
    assert!(
        !is_github_remote("https://bitbucket.org/o/r"),
        "bitbucket.org must NOT be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_rejects_githubusercontent() {
    // Why: `raw.githubusercontent.com` contains `github` but is a content
    // delivery host, not a clone remote. The host does NOT start with
    // `github-` or `github_`, and it is not `github.com`, so it must be
    // blocked. (Cloning from this host would fail anyway, but blocking it
    // prevents a misleading redirect attempt.)
    assert!(
        !is_github_remote("https://raw.githubusercontent.com/o/r/file"),
        "githubusercontent.com must NOT be recognised as GitHub"
    );
}

#[test]
fn is_github_remote_accepts_github_com_https_with_port() {
    // Why: `https://github.com:443/o/r.git` is a valid remote URL (explicit
    // port). The old substring-match handled this; the host-based approach
    // regressed on it because `split('/').next()` returned `"github.com:443"`.
    // This is the regression guard for the port-stripping fix.
    assert!(
        is_github_remote("https://github.com:443/o/r.git"),
        "https://github.com:443/… must be recognised as GitHub (port stripped)"
    );
}

#[test]
fn is_github_remote_rejects_gitea_with_github_in_path() {
    // Why: a self-hosted Gitea whose URL happens to mention "github" in the
    // path (e.g. a mirror) must not be treated as GitHub.
    assert!(
        !is_github_remote("https://gitea.example.com/mirrors/github-fork.git"),
        "gitea host with github in path must NOT match"
    );
}

// ── github_host extraction ────────────────────────────────────────────────────

#[test]
fn github_host_extracts_scp_style() {
    // Why: the most common GitHub remote form is scp-style `git@HOST:path`.
    assert_eq!(
        github_host("git@github-acme:acme-labs/aria.git"),
        "github-acme"
    );
    assert_eq!(github_host("git@github.com:owner/repo.git"), "github.com");
}

#[test]
fn github_host_extracts_https() {
    // Why: HTTPS remotes use scheme-URL form `https://HOST/path`.
    assert_eq!(
        github_host("https://github.com/owner/repo.git"),
        "github.com"
    );
    assert_eq!(github_host("https://gitlab.com/o/r"), "gitlab.com");
}

#[test]
fn github_host_extracts_ssh_url_with_user() {
    // Why: `ssh://git@HOST/path` is the RFC-compliant SSH URL form.
    assert_eq!(github_host("ssh://git@github-work/o/r"), "github-work");
}

// ── derive_project accepts SSH alias remote ──────────────────────────────────

#[test]
fn guided_derive_project_accepts_github_ssh_alias() {
    // Why: `derive_project` uses `is_github_remote` internally. With the
    // SSH-alias fix, a repo whose origin is `git@github-acme:owner/repo.git`
    // must return Some with the correct source_id.
    let tmp = tempdir_with_name("trusty_test_github_alias_derive_1705");
    let ok = git_init_with_commit(&tmp);
    if !ok {
        return;
    }
    git_remote_add(&tmp, "git@github-acme:acme-labs/aria.git");
    let result = derive_project(&tmp);
    match result {
        Some((source_id, _workspace, _git_root)) => {
            assert_eq!(
                source_id, "acme-labs/aria",
                "source_id must be parsed correctly from alias remote"
            );
        }
        None => panic!("expected Some for GitHub SSH alias remote, got None"),
    }
}

// ── fallback_protected with SSH alias does not hit GitHub-remote refusal ─────

#[tokio::test]
#[serial_test::serial]
async fn guided_fallback_does_not_refuse_github_ssh_alias_remote() {
    // Why: before this fix, `git@github-acme:acme-labs/aria.git`
    // triggered the "Auto-protected managed clones require a GitHub remote"
    // error because `is_github_remote` only matched `github.com`. The SSH alias
    // host `github-acme` was not recognised, so `fallback_protected` fell
    // into the non-GitHub refusal path. This test locks in the fix.
    // What: creates a real git repo, sets the SSH-alias remote, and calls
    // `fallback_protected`. Asserts the result is NOT the GitHub-remote
    // refusal error. (It may still be an Err from the clone attempt failing
    // due to the daemon being unreachable — that is expected and acceptable.)
    // Deliberately uses a fixture-only host/owner/repo (NOT the real
    // `github-acme` alias from the regression report above) — a developer
    // machine may have a real, reachable SSH config entry with that exact
    // name (as this repo's own maintainer's machine does), which would let
    // `ensure_base_clone` actually succeed and make this test flaky/order-
    // dependent on local SSH config instead of hermetic (discovered while
    // fixing the nested-tmux attach bug, #1873).
    // Test: this is the test; annotated `serial` because it may set REPOS_ROOT.
    let dir = tempdir_with_name("trusty_test_github_alias_fallback_1705");
    let ok = std::process::Command::new("git")
        .arg("init")
        .current_dir(&dir)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !ok {
        eprintln!(
            "guided_fallback_does_not_refuse_github_ssh_alias_remote: git unavailable, skipping"
        );
        return;
    }
    let _ = std::process::Command::new("git")
        .args([
            "remote",
            "add",
            "origin",
            "git@github-test-fixture-alias-nonexistent:acmetest/repo-fixture.git",
        ])
        .current_dir(&dir)
        .status();

    // Point REPOS_ROOT at a tempdir so we don't pollute the real repos root
    // and to make `ensure_base_clone` fail fast (base/.git absent → clone
    // attempt → network failure → Err, which is what we want to assert on).
    let repos_root = tempfile::tempdir().unwrap();
    let repos_root_key = trusty_mpm::daemon::managed_routes::inproject::REPOS_ROOT_ENV;
    let prev = std::env::var(repos_root_key).ok();
    unsafe { std::env::set_var(repos_root_key, repos_root.path()) };

    let client = reqwest::Client::new();
    let result = run_fallback_default(&client, "http://127.0.0.1:1", &dir).await;

    unsafe {
        match prev {
            Some(v) => std::env::set_var(repos_root_key, v),
            None => std::env::remove_var(repos_root_key),
        }
    }

    // The call must fail (daemon unreachable + clone fails), but NOT with the
    // "requires a GitHub remote" refusal message.
    assert!(
        result.is_err(),
        "fallback must Err (daemon unreachable / clone fails)"
    );
    let err_msg = format!("{}", result.unwrap_err());
    assert!(
        !err_msg.contains("auto-managed clones require a GitHub remote"),
        "SSH alias remote must NOT trigger GitHub-remote refusal; got: {err_msg}"
    );
    // Also confirm no framework files landed in the live checkout.
    assert!(
        !dir.join("CLAUDE.md").exists(),
        "CLAUDE.md must NOT appear in the live checkout"
    );
    assert!(
        !dir.join(".mcp.json").exists(),
        ".mcp.json must NOT appear in the live checkout"
    );
}

// ── needs_first_run_clone (#1780) ─────────────────────────────────────────────

/// Why: a non-directory path (URL, non-existent path) must return None — no git
/// operation is attempted; the check is a fast-path guard.
/// Test: itself.
#[test]
fn needs_first_run_clone_returns_none_for_non_dir() {
    assert!(needs_first_run_clone("https://github.com/owner/repo.git").is_none());
    assert!(needs_first_run_clone("/nonexistent/path/that/does/not/exist").is_none());
    assert!(needs_first_run_clone("").is_none());
}

/// Why: when the base clone directory already exists, the fn must return None
/// so the "first run" message is NOT emitted on subsequent `tm` invocations.
/// Test: itself. Marked `#[serial_test::serial]` so it cannot run concurrently
/// with other env-mutating tests (especially b-tests that also mutate
/// TRUSTY_MPM_REPOS_ROOT without holding ENV_MUTEX).
#[test]
#[serial_test::serial]
fn needs_first_run_clone_returns_none_when_clone_exists() {
    use std::process::Command;
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path();

    // Init git and add a GitHub origin.
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    if !git(&["init"]) {
        return; // no git on runner
    }
    git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:owner/already-cloned.git",
    ]);

    // Simulate the base clone already being present by creating the expected dir.
    let repos_env_key = trusty_mpm::daemon::managed_routes::inproject::REPOS_ROOT_ENV;
    let tmp_repos = tempfile::TempDir::new().unwrap();
    let base = tmp_repos.path().join("owner").join("already-cloned");
    std::fs::create_dir_all(base.join(".git")).unwrap();

    let prev = std::env::var(repos_env_key).ok();
    let result = {
        let _env_guard = ENV_MUTEX.lock().unwrap();
        unsafe { std::env::set_var(repos_env_key, tmp_repos.path()) };
        let r = needs_first_run_clone(&dir.to_string_lossy());
        unsafe {
            match prev {
                Some(v) => std::env::set_var(repos_env_key, v),
                None => std::env::remove_var(repos_env_key),
            }
        }
        r
    };
    assert!(
        result.is_none(),
        "base clone exists → must return None (no first-run message)"
    );
}

/// Why: the first `tm` invocation returns Some when the clone directory is absent,
/// giving the caller the project id and path to emit a "cloning…" message before
/// the blocking daemon request. This is the primary FIX 2 path (#1780).
/// Test: itself. Marked `#[serial_test::serial]` so it cannot run concurrently
/// with other env-mutating tests (especially b-tests that also mutate
/// TRUSTY_MPM_REPOS_ROOT without holding ENV_MUTEX).
#[test]
#[serial_test::serial]
fn needs_first_run_clone_returns_some_when_no_clone() {
    use std::process::Command;
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path();

    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    };
    if !git(&["init"]) {
        return;
    }
    git(&[
        "remote",
        "add",
        "origin",
        "git@github.com:myorg/my-new-project.git",
    ]);

    // Point repos root at an empty temp dir so the base clone definitely does NOT exist.
    let repos_env_key = trusty_mpm::daemon::managed_routes::inproject::REPOS_ROOT_ENV;
    let tmp_repos = tempfile::TempDir::new().unwrap();
    let prev = std::env::var(repos_env_key).ok();
    let result = {
        let _env_guard = ENV_MUTEX.lock().unwrap();
        unsafe { std::env::set_var(repos_env_key, tmp_repos.path()) };
        let r = needs_first_run_clone(&dir.to_string_lossy());
        unsafe {
            match prev {
                Some(v) => std::env::set_var(repos_env_key, v),
                None => std::env::remove_var(repos_env_key),
            }
        }
        r
    };
    let (proj, _path) = result.expect("must return Some for a first-run scenario");
    assert_eq!(proj, "myorg/my-new-project");
}

// ── spawn_progress_message (#1904) ────────────────────────────────────────────
// The blocking managed-spawn POST previously left the operator with zero
// feedback for the whole (potentially multi-minute) first-run clone; a spinner
// now wraps the call, and this is the pure message-formatting helper behind it.

#[test]
fn spawn_progress_message_first_run() {
    // Why: the first-run case must name the project and the destination path so
    // the operator understands why the wait is long.
    let path = PathBuf::from("/home/user/trusty-mpm-projects/owner/repo");
    let msg = spawn_progress_message(Some(&("owner/repo".to_string(), path.clone())));
    assert!(msg.contains("owner/repo"));
    assert!(msg.contains(&path.display().to_string()));
    assert!(msg.contains("first run"));
}

#[test]
fn spawn_progress_message_reuse() {
    // Why: a non-first-run launch (worktree already cloned) should show the
    // generic launching message, not the cloning-specific one.
    let msg = spawn_progress_message(None);
    assert_eq!(msg, "tm: launching new session…");
}

// ── non_github_refusal_message (#1777) ───────────────────────────────────────
// These tests verify the message helper introduced to fix the misleading
// "daemon unreachable" wording shown when the actual reason for refusal is
// "not a GitHub remote". The helper is pure — no stderr capture needed.

#[test]
fn guided_non_github_refusal_message_does_not_mention_daemon_or_start() {
    // Why: the old message wrongly said "daemon unreachable" even when the
    // daemon is running. The new message must never reference daemon
    // reachability or the `tm start` command (#1777).
    // What: call the helper with a GitLab remote and assert forbidden phrases
    // are absent.
    // Test: this is the test.
    let msg = non_github_refusal_message("git@gitlab.com:org/repo.git", Path::new("/srv/repo"));
    assert!(
        !msg.contains("daemon unreachable"),
        "refusal message must NOT blame the daemon: {msg}"
    );
    assert!(
        !msg.contains("tm start"),
        "refusal message must NOT instruct to start the daemon: {msg}"
    );
    assert!(
        !msg.contains("Start the daemon"),
        "refusal message must NOT mention starting the daemon: {msg}"
    );
}

#[test]
fn guided_non_github_refusal_message_explains_github_only_policy() {
    // Why: operators need to understand the actual reason — `tm` auto-manages
    // GitHub repositories only, not Gitea/GitLab/bare-SSH remotes.
    // What: asserts the message names "GitHub" as the requirement.
    // Test: this is the test.
    let msg = non_github_refusal_message(
        "https://gitea.example.com/org/repo.git",
        Path::new("/srv/repo"),
    );
    assert!(
        msg.contains("GitHub"),
        "refusal must name GitHub as the auto-management requirement: {msg}"
    );
    assert!(
        msg.to_lowercase().contains("auto-manag"),
        "refusal must mention auto-management scope: {msg}"
    );
}

#[test]
fn guided_non_github_refusal_message_includes_detected_remote() {
    // Why: showing the detected remote URL in the message lets the operator
    // immediately confirm which remote triggered the refusal — useful when
    // running `tm` in a repo with multiple or aliased remotes.
    // What: asserts the passed-in remote string appears verbatim in the output.
    // Test: this is the test.
    let remote = "git@gitlab.com:myorg/myrepo.git";
    let msg = non_github_refusal_message(remote, Path::new("/srv/repo"));
    assert!(
        msg.contains(remote),
        "refusal must echo the detected remote ({remote}): {msg}"
    );
}

#[test]
fn guided_non_github_refusal_message_reassures_live_checkout_untouched() {
    // Why: the operator may be anxious that `tm` modified their working tree.
    // The message must clearly state the live checkout was not touched.
    // What: asserts the reassurance phrase appears in the output.
    // Test: this is the test.
    let msg =
        non_github_refusal_message("https://bitbucket.org/org/repo.git", Path::new("/srv/repo"));
    assert!(
        msg.contains("live checkout"),
        "refusal must reassure that the live checkout was not touched: {msg}"
    );
    assert!(
        msg.contains("not touched"),
        "refusal must use the phrase 'not touched': {msg}"
    );
}

#[test]
fn guided_non_github_refusal_message_names_tm_connect_for_the_repo_root() {
    // Why (#10255): "use an explicit `tm` subcommand" left the operator unable
    // to tell what to run. The notice must name the copy-pasteable manual route
    // and say it works in the live checkout, not an isolated clone.
    // What: asserts `tm connect <git_root>` and the live-checkout caveat appear;
    // a root with a space is shell-quoted so the command pastes as one argument.
    // Test: this is the test.
    let msg = non_github_refusal_message("git@gitlab.example:org/repo.git", Path::new("/srv/repo"));
    assert!(
        msg.contains("`tm connect /srv/repo`"),
        "refusal must name `tm connect <git_root>`: {msg}"
    );
    assert!(
        msg.contains("directly in this live checkout")
            && msg.contains("not in an isolated managed clone"),
        "refusal must say `tm connect` runs in the live checkout: {msg}"
    );
    assert!(
        !msg.contains("explicit `tm` subcommand"),
        "refusal must not fall back to the unnamed-subcommand hint: {msg}"
    );
    let spaced =
        non_github_refusal_message("git@gitlab.example:o/r.git", Path::new("/srv/my repo"));
    assert!(
        spaced.contains("`tm connect '/srv/my repo'`"),
        "a root with a space must be shell-quoted: {spaced}"
    );
}

// ── #4061: bare-`tm` "not in a git project" vs. managed-pane settle race ─────

#[test]
fn plan_non_git_fallback_retries_when_env_id_present() {
    // Why: a managed-session id resolved from the environment (process or
    // tmux SESSION table) is evidence THIS pane belongs to a managed session
    // — the fallback must retry `try_inplace_relaunch` rather than
    // immediately declaring "not in a git project" (#4061).
    assert_eq!(
        plan_non_git_fallback(Some("11111111-2222-3333-4444-555555555555")),
        NonGitFallbackPlan::RetryInPlace("11111111-2222-3333-4444-555555555555".to_string())
    );
}

#[test]
fn plan_non_git_fallback_ordinary_when_no_env_id() {
    // Why: the common case — a genuinely unmanaged pane/directory — must take
    // the ordinary fast path with no extra daemon round trip (no added
    // latency, no behavior change from pre-#4061).
    assert_eq!(
        plan_non_git_fallback(None),
        NonGitFallbackPlan::OrdinaryNotGit
    );
}

#[test]
fn managed_pane_settle_pending_message_names_id() {
    // Why: the operator must see the specific session id this pane is bound
    // to, and the message must NOT read like the misleading "not in a git
    // project" hint it replaces for this case.
    let id = "11111111-2222-3333-4444-555555555555";
    let msg = managed_pane_settle_pending_message(id);
    assert!(msg.contains(id), "message must name the session id: {msg}");
    assert!(
        !msg.to_ascii_lowercase().contains("not in a git project"),
        "must not reuse the misleading non-git wording: {msg}"
    );
    assert!(
        msg.contains("run `tm` again"),
        "message must give the operator an actionable retry hint: {msg}"
    );
}

// `picker_filter_*` / `is_live_session_state_*` (#1809, #3034/#3044) moved to
// `tests_behavior_e_tests.rs` (#1916-style line-cap rebalance) — this file
// was pushed over the 1500-SLOC test cap by the #3044 reconciliation's added
// coverage; that sibling file had headroom under the same split convention
// this repo already uses for `tests_behavior_c/d/e`.

// ── #1808: daily banner uses two-panel renderer ───────────────────────────────

#[test]
fn daily_banner_two_panel_version_in_title_bar_not_content() {
    // Why (#1808): the daily `tm` banner must use `render_two_panel_banner`
    // so the version appears in the title bar (first line, starts with ╭) and
    // NOT as a separate content row. The compact `render_welcome_panel` path
    // always puts `"trusty-mpm vX.Y.Z"` in the first content row, which is the
    // old behaviour we are replacing.
    // What: builds WelcomeData (same shape the daily banner path uses) and checks
    // the two-panel output for the invariants that distinguish the new path.
    use crate::formatters::banner::two_panel::{render_two_panel_banner, strip_ansi};
    use crate::formatters::info_box::{ConsoleInfo, DaemonInfo, WelcomeData};

    colored::control::set_override(false);
    let data = WelcomeData {
        project: "owner/repo".to_string(),
        workspace: "/home/alice/trusty-mpm-projects/owner/repo".to_string(),
        user: "alice".to_string(),
        reconnecting: false,
        session_name: String::new(),
        daemon: DaemonInfo::default(),
        // #6761: the services block gained a console row.
        console: ConsoleInfo::default(),
        recent_commits: vec![],
        memory_status: "(not detected)".to_string(),
        search_status: "(not detected)".to_string(),
        review_status: "(not detected)".to_string(),
    };

    let version = env!("CARGO_PKG_VERSION");
    let banner =
        render_two_panel_banner(&data, 120, false).expect("120-col terminal must produce banner");
    let bare = strip_ansi(&banner);

    // 1. Version appears exactly once — in the title bar, never in content rows.
    let count = bare.matches(version).count();
    assert_eq!(
        count, 1,
        "version must appear exactly once (title bar only); found {count}"
    );

    // 2. First line (title bar) starts with ╭ and contains the version.
    let first = bare.lines().next().unwrap_or("");
    assert!(
        first.starts_with('╭'),
        "title bar must start with ╭: {first:?}"
    );
    assert!(
        first.contains(version),
        "title bar must contain the version: {first:?}"
    );

    // 3. Content rows must NOT contain the version string as a standalone line.
    // (The title bar is line 0; content rows follow.)
    for (i, line) in bare.lines().enumerate().skip(1) {
        // Content lines must not reproduce the version outside the border.
        let inner = line.trim_start_matches('│').trim_end_matches('│').trim();
        assert!(
            !inner.starts_with(&format!("trusty-mpm v{version}")),
            "content row {i} must not carry the version line: {line:?}"
        );
    }
    colored::control::unset_override();
}

// ── pane_identity_confirmed (#2456 review finding 1, ROUND 2) ────────────────
// Moved to `commands::pane_identity` (issue #3600) — that module is now the
// ONE shared pane-identity cross-check primitive used by this guard AND by
// `rename.rs`/`pm_guard_deny_by_default.rs`. See its module doc and test
// module for the full coverage (including this exact hijack scenario).

// ── nested_fallback_action (#2777 decommissioned-relaunch dead-end fix) ──────
// When the nested-session guard matched by tmux SESSION name but could NOT
// confirm pane identity, the pre-#2777 fallback ALWAYS reconnected
// (switch-client) — a no-op dead-end when the session is DEAD (the operator is
// already inside the session being "reconnected" to, and nothing live is there).
// `nested_fallback_action` splits dead states (relaunch in place) from
// possibly-live states (reconnect a sibling window).

#[test]
fn nested_fallback_action_relaunches_dead_states() {
    // The reported bug: bare `tm` inside a `decommissioned` session must NOT
    // switch-client to itself. Stopped/errored share the "no live runtime" trait
    // and must relaunch in place too rather than take the destructive daemon
    // /resume path a plain reconnect would reach.
    for state in ["decommissioned", "stopped", "errored"] {
        assert_eq!(
            nested_fallback_action(state),
            NestedFallbackAction::RelaunchInPlace,
            "dead state {state:?} must relaunch in place, not switch-client to self"
        );
    }
}

#[test]
fn nested_fallback_action_reconnects_live_states() {
    // A possibly-live session (its runtime may be in a genuinely different
    // sibling window of the same tmux session) must keep the switch-client
    // reconnect — that is NOT a self no-op, it brings the live pane forward.
    for state in ["active", "provisioning", "running", "some-future-state"] {
        assert_eq!(
            nested_fallback_action(state),
            NestedFallbackAction::Reconnect,
            "possibly-live state {state:?} must reconnect (default), not relaunch"
        );
    }
}

// ── nested_guard_notice (sibling-window hijack fix, follow-up to #2456) ─────

#[test]
fn nested_guard_notice_never_says_refusing() {
    // Regression guard: the old wording ("…refusing to launch a nested
    // session here.") read as a hard failure even when the immediately
    // following reconcile-relaunch succeeded. The reworded notice must never
    // contain that alarming phrasing.
    let msg = nested_guard_notice("my-session");
    assert!(
        !msg.to_lowercase().contains("refus"),
        "nested_guard_notice must not read as a refusal: {msg:?}"
    );
}

#[test]
fn nested_guard_notice_mentions_reconnect_target() {
    // The notice replaces two previously-separate lines (the refusal line and
    // a standalone "reconnecting to '{name}' instead…" line) with one — the
    // session name must still be present so the operator knows where they are
    // being reconnected.
    let msg = nested_guard_notice("my-session");
    assert!(
        msg.contains("my-session"),
        "nested_guard_notice must name the session being reconnected to: {msg:?}"
    );
    assert!(
        msg.contains("reconnecting"),
        "nested_guard_notice must still communicate the reconnect action: {msg:?}"
    );
}

#[test]
fn inplace_self_relaunch_hint_suggests_managed_resume() {
    // #2794: the honest self-relaunch hint must point at the MANAGED relaunch
    // `tm sessions resume <managed-id>` — re-spawning the runtime with the
    // tm-owned CLAUDE_CONFIG_DIR, roster, and persona intact — keyed on the
    // managed session id (`record.id`), NOT the claude conversation id.
    let mut record = make_session("tm-cto-01", "active", None);
    // A claude_session_id must NOT leak into the hint — the managed id is what
    // `tm sessions resume` takes.
    record.claude_session_id = Some("bfc69db6-cb98-4aa7-a07d-89fd69ba710b".to_string());
    let hint = inplace_self_relaunch_hint(&record);
    assert!(
        hint.contains(&format!("tm sessions resume {}", record.id)),
        "hint must suggest the managed `tm sessions resume <id>`: {hint:?}"
    );
    assert!(
        hint.contains("already inside this session's pane"),
        "hint must explain why a reconnect would be a no-op: {hint:?}"
    );
}

#[test]
fn inplace_self_relaunch_hint_never_suggests_bare_claude() {
    // #2794 regression guard: a bare `claude` (or `claude --resume <id>`)
    // launches OUTSIDE the managed session, dropping the tm-owned config —
    // the hint must NEVER suggest it, with or without a claude_session_id.
    for sid in [None, Some("abc123".to_string()), Some("   ".to_string())] {
        let mut record = make_session("tm-cto-01", "active", None);
        record.claude_session_id = sid.clone();
        let hint = inplace_self_relaunch_hint(&record);
        assert!(
            !hint.contains("claude"),
            "hint must never mention a bare `claude` (loses managed config); \
             sid={sid:?}: {hint:?}"
        );
        assert!(
            hint.contains("tm sessions resume"),
            "hint must always point at the managed resume; sid={sid:?}: {hint:?}"
        );
    }
}

// ── #4335: the nested-session guard's fail-open arm ───────────────────────

/// Serve one canned HTTP response on an ephemeral port, then stop.
///
/// Why: `guard_managed_sessions` is a thin I/O wrapper whose ONE interesting
/// behaviour — what it does when the managed-list call fails — cannot be
/// exercised without a server that fails. A real socket keeps reqwest's own
/// status/decode handling in the loop, which is where the failure modes #4335
/// cares about (5xx, unreachable, malformed body) actually surface.
/// What: binds `127.0.0.1:0`, accepts exactly one connection, drains the
/// request, writes `response`, and returns the base URL.
/// Test: used by the `guard_managed_sessions_*` cases below.
async fn serve_once(response: &'static str) -> String {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let _ = sock.write_all(response.as_bytes()).await;
            let _ = sock.flush().await;
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn guard_managed_sessions_returns_none_when_the_list_call_errors() {
    // #4335 core regression: a failing managed-list call must fail OPEN
    // (None → the guard no-ops → bare `tm` still proceeds) rather than
    // propagating an error or panicking. The behaviour is unchanged from the
    // old `.ok()?`; what changed is that it is now LOGGED, and that this arm
    // has a test at all — the absence of one is why the guard could stop
    // guarding on a cold daemon without anyone noticing.
    let url = serve_once("HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n").await;
    let client = reqwest::Client::new();

    let result = guard_managed_sessions(&client, &url).await;

    assert!(
        result.is_none(),
        "a 5xx from the daemon must fail open to None, not error out"
    );
}

#[tokio::test]
async fn guard_managed_sessions_returns_none_when_the_daemon_is_unreachable() {
    // The other cold-daemon shape: nothing listening at all. Same fail-open
    // contract — a down daemon must never block bare `tm`.
    let client = reqwest::Client::new();

    // Port 1 on loopback: reserved, never bound by a normal process.
    let result = guard_managed_sessions(&client, "http://127.0.0.1:1").await;

    assert!(
        result.is_none(),
        "an unreachable daemon must fail open to None"
    );
}

#[tokio::test]
async fn guard_managed_sessions_returns_sessions_on_success() {
    // The positive half: a well-formed listing must reach the guard intact,
    // so the fail-open arms above are proven to be FAILURE paths and not the
    // function's only behaviour.
    let body = concat!(
        r#"{"sessions":[{"id":"11111111-2222-3333-4444-555555555555","#,
        r#""name":"tm-demo-01","state":"active","#,
        r#""created_at":"2026-07-29T00:00:00Z"}]}"#
    );
    let response: &'static str = Box::leak(
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{}",
            body.len(),
            body
        )
        .into_boxed_str(),
    );
    let url = serve_once(response).await;
    let client = reqwest::Client::new();

    let sessions = guard_managed_sessions(&client, &url)
        .await
        .expect("a well-formed listing must reach the guard");

    assert_eq!(sessions.len(), 1, "the listing must survive intact");
    assert_eq!(sessions[0].name, "tm-demo-01");
}
