//! The task-id check on relays and PM dispatches (#12897).
//!
//! Why: a relay into a PM session and a PM's `Agent`/`Task` dispatch must name
//! the Intent Ledger task they serve, so the turn ledger can attribute the
//! work. The check warns for one release, then refuses. One
//! setting carries both values, and [`TaskRefMode`]'s `Default` is the single
//! place a later release flips.
//! What: [`TaskRefMode`] (`[pm] task_ref_mode` in `~/.trusty-mpm/config.toml`),
//! [`resolve_mode`] / [`mode_at`] / [`mode_default`] to read it, and the two
//! grammar checks [`relay_has_task`] and [`dispatch_has_task`]. Both checks
//! call `trusty_architect`'s one matcher, so the id grammar has no second Rust
//! spelling here. Grammar only: no ledger lookup.
//! Test: the `tests` module below.

use std::path::Path;

use serde::{Deserialize, Serialize};
use trusty_architect::tasks::track::tag::{TaskAnchor, task_ref};

use crate::core::config::MpmConfig;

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
     [pm] task_ref_mode is \"warn\", and will be refused under \"refuse\"";

/// Whether one-line relay text carries a ledger `Task: <id>` token anywhere.
///
/// Test: `relay_and_dispatch_checks_take_ledger_ids_only`.
pub fn relay_has_task(text: &str) -> bool {
    task_ref(text, TaskAnchor::Token).is_some()
}

/// Whether a dispatch prompt has a line starting `Task: <ledger id>`.
///
/// Test: `relay_and_dispatch_checks_take_ledger_ids_only`.
pub fn dispatch_has_task(prompt: &str) -> bool {
    task_ref(prompt, TaskAnchor::Line).is_some()
}

/// The mode under `<root>/config.toml`, plus the warning to log when a file
/// that exists could not be read or parsed.
///
/// Why: a broken file drops the whole config, so the compiled default applies;
/// the operator must learn that a `refuse` they wrote is not in force.
/// What: [`MpmConfig::load_reporting`]; on a fault, a warning naming
/// [`CONFIG_KEY`] and the mode in force. An absent file is not a fault.
/// Test: `task_ref_mode_malformed_file_uses_default_and_warns`,
/// `task_ref_mode_parses_both_values_and_defaults_to_warn`.
pub fn resolve_mode(root: &Path) -> (TaskRefMode, Option<String>) {
    let (cfg, fault) = MpmConfig::load_reporting(root);
    let mode = cfg.pm.task_ref_mode;
    let warning = fault.then(|| {
        format!(
            "{CONFIG_KEY}: config.toml under {} could not be read or parsed; \
             the compiled default \"{}\" applies",
            root.display(),
            mode.as_str()
        )
    });
    (mode, warning)
}

/// [`resolve_mode`], logging its warning once at `warn`.
pub fn mode_at(root: &Path) -> TaskRefMode {
    let (mode, warning) = resolve_mode(root);
    if let Some(warning) = warning {
        tracing::warn!("{warning}");
    }
    mode
}

/// [`mode_at`] under the operator's `~/.trusty-mpm/`; the compiled default
/// when no home directory resolves.
pub fn mode_default() -> TaskRefMode {
    match dirs::home_dir() {
        Some(home) => mode_at(&crate::core::config_base::framework_root_under(&home)),
        None => {
            tracing::warn!("{CONFIG_KEY}: home directory unavailable; using the compiled default");
            TaskRefMode::default()
        }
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

    // #12897: a malformed or unreadable file, in each mode, falls to the
    // compiled default and yields one warning naming the setting.
    #[test]
    fn task_ref_mode_malformed_file_uses_default_and_warns() {
        for text in [
            "[pm]\ntask_ref_mode = \"refuse\"\n[pm\n",
            "[pm]\ntask_ref_mode = \"warn\"\nbroken = \n",
            "[pm]\ntask_ref_mode = \"block\"\n",
        ] {
            let root = root_with(Some(text));
            let (mode, warning) = resolve_mode(root.path());
            assert_eq!(mode, TaskRefMode::default(), "{text}");
            let warning = warning.expect("a fault warns");
            assert!(warning.contains(CONFIG_KEY), "{warning}");
        }
        // Unreadable: `config.toml` is a directory.
        let unreadable = root_with(None);
        std::fs::create_dir(unreadable.path().join("config.toml")).expect("mkdir");
        let (mode, warning) = resolve_mode(unreadable.path());
        assert_eq!(mode, TaskRefMode::default());
        assert!(warning.is_some_and(|w| w.contains(CONFIG_KEY)));
    }

    /// #12897: one config.toml, one mode on every surface: `(file, mode, fault
    /// named)`. The same rows run in trusty-architect `tests/tasks_w3d2_tag.rs`
    /// and in `python/trusty-architect/tests/test_task_tag.py` (relay.sh).
    const MODE_CASES: [(Option<&str>, TaskRefMode, bool); 11] = [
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
