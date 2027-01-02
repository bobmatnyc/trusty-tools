//! No wildcard delete under a shared temp root (#13814).
//!
//! Why: on 12-14 three agents in three sessions cleaned up with
//! `rm -f /tmp/<prefix>-*` or `rm -rf /var/folders/*/*/T/tmp.*`. A shared temp
//! root holds every session's files, so the wildcard removed another
//! session's helper files, twice that day.
//! What: [`shared_temp_wildcard_refusal`] refuses an `rm` in program position
//! whose target, resolved against the tracked `cd`, has a glob (`*`, `?`, `[`)
//! in its final component and whose parent is a shared temp root: `/tmp`, or
//! `/var/folders/<x>/<y>/T` with any `<x>` and `<y>`, globs included. `rm`'s
//! own flags are skipped the way the destructive-delete rule skips them, so
//! `-f`, `-rf`, `-fr` and `--force` read alike.
//! Where it runs: `tm hook --pm-guard` (through `delete_refusal`) and the
//! always-on `tm hook --pm-guard-shadow` (through `pm_guard_min`), so
//! `[pm_guard] enabled = false` does not switch it off (owner ruling Dqu).
//! Residual, stated rather than hidden: `/private/tmp` and
//! `/private/var/folders` (the macOS real paths) are not built forms; a quoted
//! glob is read as one; `find /tmp -name 'x*' -delete`, a glob held in a
//! variable and a delete inside a script are not judged.
//! Test: `shared_temp_wildcard_tests.rs`; end to end,
//! `pm_guard_refuses_a_wildcard_delete_under_a_shared_temp_root_13814` and
//! `shadow_refuses_a_wildcard_delete_with_the_full_guard_off_13814`.

use std::path::{Component, Path};

use crate::commands::hook_rewrite::first_command_token;
use crate::commands::pm_guard_bash::destructive_delete::{delete_targets, verb_name};
use crate::commands::pm_guard_bash::{PathEnv, resolve_target_path, split_shell_segments};
use crate::commands::program_word::resolve_program_word;

/// Refuse a wildcard `rm` under a shared temp root, judged against the guard
/// process's environment.
///
/// Why: a shared temp root holds other sessions' files; see the module doc.
/// What: `Some(reason)` naming the command and the `mktemp -d` form, else
/// `None`. Never touches the filesystem.
/// Test: `refuses_the_observed_wildcard_deletes_13814`,
/// `allows_concrete_and_non_temp_deletes_13814`,
/// `pm_guard_refuses_a_wildcard_delete_under_a_shared_temp_root_13814`.
pub(crate) fn shared_temp_wildcard_refusal(command: &str, cwd: &Path) -> Option<String> {
    shared_temp_wildcard_refusal_in(command, cwd, &PathEnv::from_process())
}

/// [`shared_temp_wildcard_refusal`] with the environment as data, so a test
/// can pin `$TMPDIR` and `$HOME`.
fn shared_temp_wildcard_refusal_in(command: &str, cwd: &Path, env: &PathEnv) -> Option<String> {
    let mut effective_cwd = cwd.to_path_buf();
    for segment in split_shell_segments(command) {
        let trimmed = segment.trim();
        let Some(argv) = shlex::split(trimmed) else {
            continue;
        };
        if first_command_token(trimmed).as_deref() == Some("cd") {
            if let Some(dest) = argv.get(1) {
                effective_cwd = resolve_target_path(dest, &effective_cwd, env);
            }
            continue;
        }
        let Ok(word) = resolve_program_word(&argv) else {
            continue;
        };
        if word.lookup || argv.get(word.index).map(|w| verb_name(w)) != Some("rm") {
            continue;
        }
        let tail = argv.get(word.index + 1..).unwrap_or_default();
        let hit = delete_targets("rm", tail)
            .iter()
            .any(|t| is_shared_temp_wildcard(&resolve_target_path(t, &effective_cwd, env)));
        if hit {
            return Some(refusal(trimmed));
        }
    }
    None
}

/// Whether `path`'s final component is a glob directly under a shared temp root.
fn is_shared_temp_wildcard(path: &Path) -> bool {
    let glob = path
        .file_name()
        .and_then(|f| f.to_str())
        .is_some_and(|f| f.contains(['*', '?', '[']));
    glob && path.parent().is_some_and(is_shared_temp_root)
}

/// `/tmp`, or `/var/folders/<x>/<y>/T` (macOS's per-user `$TMPDIR`).
fn is_shared_temp_root(dir: &Path) -> bool {
    if dir == Path::new("/tmp") {
        return true;
    }
    let parts: Vec<Component<'_>> = dir.components().collect();
    let [
        Component::RootDir,
        var,
        folders,
        Component::Normal(_),
        Component::Normal(_),
        t,
    ] = parts.as_slice()
    else {
        return false;
    };
    let named = |c: &Component<'_>, name: &str| c.as_os_str() == name;
    named(var, "var") && named(folders, "folders") && named(t, "T")
}

/// The refusal for `shape`, naming the `mktemp -d` form.
fn refusal(shape: &str) -> String {
    // #13814: name the safe form, as the by-name kill floor does (#12199).
    format!(
        "`{shape}` deletes by wildcard under a shared temp root (`/tmp` or \
         `/var/folders/*/*/T/`), which removes other sessions' files (#13814). \
         Make one directory with `d=$(mktemp -d)`, keep every temp file in it, \
         and delete only that path: `rm -rf \"$d\"`"
    )
}

#[cfg(test)]
#[path = "shared_temp_wildcard_tests.rs"]
mod tests;
