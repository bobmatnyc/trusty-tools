//! The task-id check on relays and PM dispatches (#12897).
//!
//! Why: a relay into a PM session and a PM's `Agent`/`Task` dispatch must name
//! the Intent Ledger task they serve, so the turn ledger can attribute the
//! work. The check warned for one release (2.0) and now refuses by default
//! (#13308); an explicit `warn` is the opt-out for one more release. One
//! setting carries both values, and [`TaskRefMode`]'s `Default` is the single
//! place the default lives. Every fault resolves to that default, so a
//! config the reader cannot use refuses, never warns.
//! What: [`TaskRefMode`] (`[pm] task_ref_mode` in `~/.trusty-mpm/config.toml`),
//! [`resolve_mode`] / [`mode_default`] to read it, [`relay_warning`] for the
//! relay answer, and the two grammar checks [`relay_has_task`] and
//! [`dispatch_has_task`]. The mode and the id grammar both come from
//! `trusty_architect`'s one reader and one id matcher, so the relay path
//! (relay.sh) and this crate cannot disagree. Grammar only: no ledger lookup.
//! Test: the `tests` module below.

use std::path::Path;

use serde::{Deserialize, Serialize};
use trusty_architect::tasks::track::tag::{TaskAnchor, task_ref};
use trusty_architect::tasks::track::tag_mode::{self, ModeFault};

use crate::core::subagent_task_roundtrip::dispatch_task;

/// The config key, as warnings and refusals name it.
pub const CONFIG_KEY: &str = "[pm] task_ref_mode";

/// What a relay or PM dispatch with no `Task: <id>` reference gets.
///
/// Why: the owner ruled a one-release warning before refusal; 2.0 warned, and
/// the release after it refuses (#13308). The variant marked `#[default]` is
/// the compiled default.
/// What: `warn` delivers with a warning; `refuse` refuses before anything is
/// typed or any agent starts.
/// Test: `task_ref_mode_parses_both_values_and_defaults_to_refuse`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskRefMode {
    /// Deliver, and say the reference is missing; an explicit opt-out only.
    Warn,
    /// Refuse the relay or dispatch.
    // #13308: the post-2.0.0 flip; refuse is the compiled default.
    #[default]
    Refuse,
}

impl TaskRefMode {
    /// The config spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::Refuse => "refuse",
        }
    }
}

/// The sentence every task-id warning and refusal carries (#13308).
///
/// Why: sessions put a goal id on the `Task:` line (`Task: <code>-G05@1223`),
/// were warned on every dispatch, and the refuse default turns that into a
/// refusal. The grammar still takes `-T` ids only; the text says so and names
/// what to do instead.
/// Test: `every_relay_text_says_a_goal_id_is_no_task_id`,
/// `every_dispatch_text_says_a_goal_id_is_no_task_id`.
pub const GOAL_ID_NOTE: &str = "A goal id such as `zz-G05` is not accepted as a task id; \
     work with no task of its own goes under an existing task id, or waits until it has one.";

/// Why a relay was refused; the HTTP 409 and MCP `reason` carry it.
// #13308: the literal repeats GOAL_ID_NOTE; the tests assert the two agree.
pub const RELAY_REFUSED_REASON: &str = "task_id_missing: a relay into a PM session needs a \
     `Task: <id>` reference naming its Intent Ledger task (`Task: zz-T0x@0101` or \
     `Task: zz-T0x`); nothing was typed. A goal id such as `zz-G05` is not accepted as a \
     task id; work with no task of its own goes under an existing task id, or waits until \
     it has one.";

/// The warning a delivered relay with no reference carries.
pub const RELAY_WARNING: &str = "task_id_missing: this relay names no `Task: <id>` Intent \
     Ledger task (`Task: zz-T0x@0101` or `Task: zz-T0x`); it was delivered because \
     tm's config.toml sets [pm] task_ref_mode = \"warn\", an opt-out of the default \
     \"refuse\" that a later release removes. A goal id such as `zz-G05` is not accepted \
     as a task id; work with no task of its own goes under an existing task id, or waits \
     until it has one.";

/// Whether one-line relay text carries a ledger `Task: <id>` token anywhere.
///
/// Test: `relay_and_dispatch_checks_take_ledger_ids_only`.
pub fn relay_has_task(text: &str) -> bool {
    task_ref(text, TaskAnchor::Token).is_some()
}

/// Whether a dispatch prompt has a line that binds a ledger task.
///
/// What: asks the binder's [`dispatch_task`], so the guard never passes a line
/// the daemon would not bind (#14486).
/// Test: `relay_and_dispatch_checks_take_ledger_ids_only`,
/// `subagent_task_roundtrip_guard_and_binder_agree`.
pub fn dispatch_has_task(prompt: &str) -> bool {
    dispatch_task(prompt).is_some()
}

/// The mode under `<root>/config.toml`, plus the fault to name to the caller
/// when the file's setting could not be used.
///
/// Why: a `refuse` the operator wrote must never silently become `warn`; the
/// caller learns that the compiled default, not the file, chose the mode.
/// What: `trusty_architect`'s [`tag_mode::mode_of_file`], the reader relay.sh's
/// twin follows (#12897), so the daemon, the PM hook and the relay path give
/// one file one mode. An absent file or key is the default with no fault; an
/// unreadable file or a setting the reader refuses is the default with a
/// fault naming [`CONFIG_KEY`]; the default is `refuse`, so no fault
/// downgrades a check to `warn`. A syntax error elsewhere in the file does not
/// change the mode. The fault is also logged at `warn`.
/// Test: `resolve_mode_agrees_with_the_relay_path_on_every_form`,
/// `task_ref_mode_malformed_file_uses_default_and_names_the_fault`,
/// `task_ref_mode_parses_both_values_and_defaults_to_refuse`.
pub fn resolve_mode(root: &Path) -> (TaskRefMode, Option<String>) {
    let path = root.join("config.toml");
    let detail = match tag_mode::mode_of_file(&path) {
        Ok(Some("refuse")) => return (TaskRefMode::Refuse, None),
        Ok(Some("warn")) => return (TaskRefMode::Warn, None),
        Ok(None) => return (TaskRefMode::default(), None),
        // #13308: only an explicit "warn" warns; a value the reader passed
        // that is neither is a fault, and the fault takes the refuse default.
        Ok(Some(other)) => format!("{CONFIG_KEY} is {other:?} in {}", path.display()),
        Err(ModeFault::Unreadable(e)) => format!("{} could not be read ({e})", path.display()),
        Err(ModeFault::Malformed(e)) => format!("{e} in {}", path.display()),
    };
    default_with_fault(&detail)
}

/// The compiled default, and the fault naming why it applies.
fn default_with_fault(detail: &str) -> (TaskRefMode, Option<String>) {
    let mode = TaskRefMode::default();
    let fault = format!(
        "{CONFIG_KEY} could not be used: {detail}; the compiled default \"{}\" applies",
        mode.as_str()
    );
    tracing::warn!("{fault}");
    (mode, Some(fault))
}

/// [`resolve_mode`] under the operator's `~/.trusty-mpm/`; the compiled
/// default, with a fault, when no home directory resolves.
pub fn mode_default() -> (TaskRefMode, Option<String>) {
    match dirs::home_dir() {
        Some(home) => resolve_mode(&crate::core::config_base::framework_root_under(&home)),
        None => default_with_fault("no home directory resolves"),
    }
}

/// The `warning` a relay answer carries: the gate's warn-mode notice, the
/// config fault, both, or neither.
///
/// Why: a relay let through because the file could not be used must say so,
/// never that the file says "warn" (#12897).
/// What: no fault gives [`RELAY_WARNING`] when the gate warned; a fault gives
/// a warning naming it, worded for whether the relay named a task.
/// Test: `relay_warning_names_the_fault_instead_of_the_file`.
pub fn relay_warning(fault: Option<&str>, gate_warned: bool) -> Option<String> {
    match (fault, gate_warned) {
        (None, false) => None,
        (None, true) => Some(RELAY_WARNING.to_owned()),
        (Some(fault), true) => Some(format!(
            "task_id_missing: this relay names no `Task: <id>` Intent Ledger task \
             (`Task: zz-T0x@0101` or `Task: zz-T0x`); it was delivered because {fault}. \
             {GOAL_ID_NOTE}"
        )),
        (Some(fault), false) => Some(fault.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root_with(content: Option<&str>) -> tempfile::TempDir {
        let dir = crate::test_support::hermetic_temp_dir();
        if let Some(content) = content {
            std::fs::write(dir.path().join("config.toml"), content).expect("write config");
        }
        dir
    }

    // #13308: both values parse; an absent file or key is refuse, with no warning.
    #[test]
    fn task_ref_mode_parses_both_values_and_defaults_to_refuse() {
        let refuse = root_with(Some("[pm]\ntask_ref_mode = \"refuse\"\n"));
        assert_eq!(resolve_mode(refuse.path()), (TaskRefMode::Refuse, None));
        let warn = root_with(Some("[pm]\ntask_ref_mode = \"warn\"\n"));
        assert_eq!(resolve_mode(warn.path()), (TaskRefMode::Warn, None));
        let no_key = root_with(Some("[pm]\ncircuit_breaker = true\n"));
        assert_eq!(resolve_mode(no_key.path()), (TaskRefMode::Refuse, None));
        let empty = root_with(Some(""));
        assert_eq!(resolve_mode(empty.path()), (TaskRefMode::Refuse, None));
        let absent = root_with(None);
        assert_eq!(resolve_mode(absent.path()), (TaskRefMode::Refuse, None));
        assert_eq!(TaskRefMode::default(), TaskRefMode::Refuse);
    }

    // #13308: a setting the reader refuses (an unknown value included), or an
    // unreadable file, falls to the refuse default and yields one fault naming
    // the setting; no fault path warns.
    #[test]
    fn task_ref_mode_malformed_file_uses_default_and_names_the_fault() {
        for text in [
            "[pm]\ntask_ref_mode = \"refuse\"\n[pm\n",
            "[pm]\ntask_ref_mode = \"warn\"\n[pm]\nx = 1\n",
            "[pm]\ntask_ref_mode = \"block\"\n",
        ] {
            let root = root_with(Some(text));
            let (mode, warning) = resolve_mode(root.path());
            assert_eq!(mode, TaskRefMode::Refuse, "{text}");
            let warning = warning.expect("a fault warns");
            assert!(warning.contains(CONFIG_KEY), "{warning}");
            assert!(warning.contains("could not be used"), "{warning}");
        }
        // Unreadable: `config.toml` is a directory.
        let unreadable = root_with(None);
        std::fs::create_dir(unreadable.path().join("config.toml")).expect("mkdir");
        let (mode, warning) = resolve_mode(unreadable.path());
        assert_eq!(mode, TaskRefMode::Refuse);
        assert!(warning.is_some_and(|w| w.contains(CONFIG_KEY)));
    }

    // #12897: a fault replaces the "because the file says warn" wording.
    #[test]
    fn relay_warning_names_the_fault_instead_of_the_file() {
        assert_eq!(relay_warning(None, false), None);
        assert_eq!(relay_warning(None, true).as_deref(), Some(RELAY_WARNING));
        let fault = "[pm] task_ref_mode could not be used: x";
        let missing = relay_warning(Some(fault), true).expect("a warning");
        assert!(
            missing.contains(fault) && missing.contains("Task: <id>"),
            "{missing}"
        );
        assert!(!missing.contains("is \"warn\""), "{missing}");
        assert_eq!(relay_warning(Some(fault), false).as_deref(), Some(fault));
    }

    /// #12897: one config.toml, one mode on every surface: `(file, mode, fault
    /// named)`. The same files run in trusty-architect `tests/tasks_w3d2_tag.rs`
    /// and in `python/trusty-architect/tests/test_task_tag.py` (relay.sh).
    /// #13308: rows the default decides (no key, or a fault) are `refuse` here;
    /// the relay.sh twin still defaults to `warn` until it flips too.
    const MODE_CASES: [(Option<&str>, TaskRefMode, bool); 15] = [
        (
            Some("[pm]\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("pm.task_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("pm = { task_ref_mode = \"refuse\" }\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("[pm]\ntask_ref_mode = \"refuse\"\n[other]\nbroken = \n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("[pm]\ntask_ref_mode = \"refuse\"\n[pm]\nx = 1\n"),
            TaskRefMode::Refuse,
            true,
        ),
        (None, TaskRefMode::Refuse, false),
        (Some("[pm]\nx = 1\n"), TaskRefMode::Refuse, false),
        (
            Some("[pm]\ntask_ref_mode = \"Refuse\"\n"),
            TaskRefMode::Refuse,
            true,
        ),
        (
            Some("[tool]\npm.task_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("[pm\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            true,
        ),
        (
            Some("[pm]\ntask_ref_mode = \"refuse\"\ntask_ref_mode = \"warn\"\n"),
            TaskRefMode::Refuse,
            true,
        ),
        (
            Some("[pm]\nl = [\n  [1, 2],\n  \"a]\",\n]\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("[tool]\ndoc = \"\"\"\n[pm]\nx = 1\n\"\"\"\n[pm]\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("\u{feff}[pm]\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            false,
        ),
        (
            Some("[pm]\ndoc = \"\"\"\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Refuse,
            true,
        ),
    ];

    // #12897: the daemon and the PM hook resolve every row as the relay path does.
    #[test]
    fn resolve_mode_agrees_with_the_relay_path_on_every_form() {
        for (file, mode, fault) in MODE_CASES {
            let root = root_with(file);
            let (got, warning) = resolve_mode(root.path());
            assert_eq!((got, warning.is_some()), (mode, fault), "{file:?}");
        }
    }

    // #13308: every relay refusal and warning says a goal id is no task id and
    // where task-less work goes; literal phrases, so the old wording fails here.
    #[test]
    fn every_relay_text_says_a_goal_id_is_no_task_id() {
        let fault = "[pm] task_ref_mode could not be used: zz";
        for text in [
            GOAL_ID_NOTE.to_owned(),
            RELAY_REFUSED_REASON.to_owned(),
            RELAY_WARNING.to_owned(),
            relay_warning(Some(fault), true).expect("a warning"),
        ] {
            assert!(text.contains(GOAL_ID_NOTE), "{text}");
            assert!(text.contains("is not accepted as a task id"), "{text}");
            assert!(
                text.contains("goes under an existing task id, or waits"),
                "{text}"
            );
        }
        // The grammar is unchanged: a goal id still fails both checks.
        assert!(!relay_has_task("Task: zz-G05@1223"));
        assert!(!dispatch_has_task("Task: zz-G05@1223\nDo it."));
    }

    // #12897: only Intent Ledger ids pass; relays read a token, dispatches a line.
    #[test]
    fn relay_and_dispatch_checks_take_ledger_ids_only() {
        for ok in [
            "Task: zz-T0x@0101",
            "Task: zz-T0x",
            "rebase now. Task: zz-T00@0101",
        ] {
            assert!(relay_has_task(ok), "{ok}");
        }
        for bad in ["Task: ti-G01", "Task: #12897", "Task: T93", "rebase now"] {
            assert!(!relay_has_task(bad), "{bad}");
            assert!(!dispatch_has_task(bad), "{bad}");
        }
        assert!(dispatch_has_task("Goal: zz-G00\nTask: zz-T00@0101\nDo it."));
        assert!(!dispatch_has_task("Do it. Task: zz-T00@0101"));
    }
}
