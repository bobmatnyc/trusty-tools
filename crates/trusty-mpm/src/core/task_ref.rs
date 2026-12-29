//! The task-id check on relays and PM dispatches (#12897).
//!
//! Why: a relay into a PM session and a PM's `Agent`/`Task` dispatch must name
//! the Intent Ledger task they serve, so the turn ledger can attribute the
//! work. The check warns for one release, then refuses. One
//! setting carries both values, and [`TaskRefMode`]'s `Default` is the single
//! place a later release flips.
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
/// Why: the owner ruled a one-release warning before refusal; the variant
/// marked `#[default]` is the compiled default, and moving that marker is the
/// whole flip.
/// What: `warn` delivers with a warning; `refuse` refuses before anything is
/// typed or any agent starts.
/// Test: `task_ref_mode_parses_both_values_and_defaults_to_warn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskRefMode {
    /// Deliver, and say the reference is missing (2.0).
    #[default]
    Warn,
    /// Refuse the relay or dispatch.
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

/// Why a relay was refused; the HTTP 409 and MCP `reason` carry it.
pub const RELAY_REFUSED_REASON: &str = "task_id_missing: a relay into a PM session needs a \
     `Task: <id>` reference naming its Intent Ledger task (`Task: zz-T0x@0101` or \
     `Task: zz-T0x`); nothing was typed";

/// The warning a delivered relay with no reference carries.
pub const RELAY_WARNING: &str = "task_id_missing: this relay names no `Task: <id>` Intent \
     Ledger task (`Task: zz-T0x@0101` or `Task: zz-T0x`); it was delivered because \
     the task-ref mode in force is \"warn\" ([pm] task_ref_mode, default \"warn\"), and \
     will be refused under \"refuse\"";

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
/// fault naming [`CONFIG_KEY`]. A syntax error elsewhere in the file does not
/// change the mode. The fault is also logged at `warn`.
/// Test: `resolve_mode_agrees_with_the_relay_path_on_every_form`,
/// `task_ref_mode_malformed_file_uses_default_and_warns`,
/// `task_ref_mode_parses_both_values_and_defaults_to_warn`.
pub fn resolve_mode(root: &Path) -> (TaskRefMode, Option<String>) {
    let path = root.join("config.toml");
    let detail = match tag_mode::mode_of_file(&path) {
        Ok(Some("refuse")) => return (TaskRefMode::Refuse, None),
        Ok(Some(_)) => return (TaskRefMode::Warn, None),
        Ok(None) => return (TaskRefMode::default(), None),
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
             (`Task: zz-T0x@0101` or `Task: zz-T0x`); it was delivered because {fault}"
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

    // #12897: both values parse; an absent file or key is warn, with no warning.
    #[test]
    fn task_ref_mode_parses_both_values_and_defaults_to_warn() {
        let refuse = root_with(Some("[pm]\ntask_ref_mode = \"refuse\"\n"));
        assert_eq!(resolve_mode(refuse.path()), (TaskRefMode::Refuse, None));
        let warn = root_with(Some("[pm]\ntask_ref_mode = \"warn\"\n"));
        assert_eq!(resolve_mode(warn.path()), (TaskRefMode::Warn, None));
        let no_key = root_with(Some("[pm]\ncircuit_breaker = true\n"));
        assert_eq!(resolve_mode(no_key.path()), (TaskRefMode::Warn, None));
        let absent = root_with(None);
        assert_eq!(resolve_mode(absent.path()), (TaskRefMode::Warn, None));
        assert_eq!(TaskRefMode::default(), TaskRefMode::Warn);
    }

    // #12897: a setting the reader refuses, or an unreadable file, falls to
    // the compiled default and yields one fault naming the setting.
    #[test]
    fn task_ref_mode_malformed_file_uses_default_and_warns() {
        for text in [
            "[pm]\ntask_ref_mode = \"refuse\"\n[pm\n",
            "[pm]\ntask_ref_mode = \"warn\"\n[pm]\nx = 1\n",
            "[pm]\ntask_ref_mode = \"block\"\n",
        ] {
            let root = root_with(Some(text));
            let (mode, warning) = resolve_mode(root.path());
            assert_eq!(mode, TaskRefMode::default(), "{text}");
            let warning = warning.expect("a fault warns");
            assert!(warning.contains(CONFIG_KEY), "{warning}");
            assert!(warning.contains("could not be used"), "{warning}");
        }
        // Unreadable: `config.toml` is a directory.
        let unreadable = root_with(None);
        std::fs::create_dir(unreadable.path().join("config.toml")).expect("mkdir");
        let (mode, warning) = resolve_mode(unreadable.path());
        assert_eq!(mode, TaskRefMode::default());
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
    /// named)`. The same rows run in trusty-architect `tests/tasks_w3d2_tag.rs`
    /// and in `python/trusty-architect/tests/test_task_tag.py` (relay.sh).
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
            TaskRefMode::Warn,
            true,
        ),
        (None, TaskRefMode::Warn, false),
        (Some("[pm]\nx = 1\n"), TaskRefMode::Warn, false),
        (
            Some("[pm]\ntask_ref_mode = \"Refuse\"\n"),
            TaskRefMode::Warn,
            true,
        ),
        (
            Some("[tool]\npm.task_ref_mode = \"refuse\"\n"),
            TaskRefMode::Warn,
            false,
        ),
        (
            Some("[pm\ntask_ref_mode = \"refuse\"\n"),
            TaskRefMode::Warn,
            true,
        ),
        (
            Some("[pm]\ntask_ref_mode = \"refuse\"\ntask_ref_mode = \"warn\"\n"),
            TaskRefMode::Warn,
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
            TaskRefMode::Warn,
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
