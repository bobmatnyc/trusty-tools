//! Tests for [`super`]: the PM-only `tm hook --capture-prompt` registration
//! (#9389).

use std::path::Path;

use serde_json::Value;
use tempfile::tempdir;

use super::super::architect_hooks::ArchitectHooks;
use super::super::project_hooks::project_managed_hook_additions_for_profile;
use super::super::settings::write_project_hooks_with;
use super::super::turn_task_hooks::turn_task_group;
use super::*;

/// The installed-looking binary every test pins.
const EXE: &str = "/usr/local/bin/tm";

/// The additions for toggle bits `bits` and `architect`.
fn additions(bits: u8, architect: Option<ArchitectHooks>) -> Value {
    let on = |bit: u8| bits & (1 << bit) != 0;
    project_managed_hook_additions_for_profile(
        Some(Path::new(EXE)),
        on(0),
        on(1),
        on(2),
        on(3),
        architect,
    )
    .expect("additions")
}

/// How many capture commands sit anywhere in `settings`, and whether the
/// capture group sits on `UserPromptSubmit` right before the turn-task group.
fn capture_count(settings: &Value) -> (usize, bool) {
    let total = settings.to_string().matches(CAPTURE_PROMPT_SUFFIX).count();
    let placed = settings["hooks"]["UserPromptSubmit"]
        .as_array()
        .is_some_and(|groups| {
            groups.ends_with(&[
                prompt_capture_group(Path::new(EXE)),
                turn_task_group(Path::new(EXE)),
            ])
        });
    (total, placed)
}

#[test]
fn pm_sessions_register_the_capture_group_and_the_architect_does_not() {
    for bits in 0u8..16 {
        let pm = additions(bits, None);
        assert_eq!(capture_count(&pm), (1, true), "PM bits {bits:04b}: {pm}");
        for direct_commands in [false, true] {
            let arch = additions(bits, Some(ArchitectHooks { direct_commands }));
            assert_eq!(
                capture_count(&arch).0,
                0,
                "Architect bits {bits:04b}: {arch}"
            );
        }
    }
    let group = prompt_capture_group(Path::new(EXE));
    assert_eq!(group["matcher"], "");
    assert_eq!(
        group["hooks"][0]["command"],
        format!("{EXE} hook --capture-prompt")
    );
    assert_eq!(group["hooks"][0]["timeout"], 10);
    assert!(group["hooks"][0].get("onFailure").is_none(), "fails open");
    assert!(is_prompt_capture_hook_command(
        "/x/tm hook --capture-prompt"
    ));
    assert!(!is_prompt_capture_hook_command("/x/tm hook --turn-task"));
}

/// A relaunch keeps one group; a flip to the Architect strips it.
#[test]
fn a_relaunch_keeps_one_capture_group_and_a_flip_to_architect_strips_it() {
    let dir = tempdir().expect("dir");
    let write = |v: Value| -> Value {
        write_project_hooks_with(dir.path(), Ok(v)).expect("write");
        let text =
            std::fs::read_to_string(dir.path().join(".claude/settings.json")).expect("settings");
        serde_json::from_str(&text).expect("json")
    };
    write(additions(1, None));
    let again = write(additions(1, None));
    assert_eq!(capture_count(&again), (1, true), "{again}");
    let flipped = write(additions(
        1,
        Some(ArchitectHooks {
            direct_commands: false,
        }),
    ));
    assert_eq!(capture_count(&flipped).0, 0, "{flipped}");
}
