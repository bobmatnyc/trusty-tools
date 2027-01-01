//! `tm doctor` resume-counter probe (#14317).
//!
//! Why: a `resume-breaker.json` the daemon cannot read, or cannot write, stops
//! every automatic resume (#14317). The daemon says so only in a warning on
//! `trusty_mpm::resume_park`, and `tm session list` still shows the held
//! sessions as plain `stopped`, so the condition is otherwise invisible.
//! What: one read-only `resume_breaker` row. It reads the counter beside
//! `sessions.json` and parses it as the daemon's own type. Absent or parsable
//! is `Ok`; unreadable, unparsable, or in a directory this user cannot write
//! is `Warn`, naming each auto-resumable session it holds and its
//! `tm session resume <id>` command. It never writes, creates or repairs a
//! file.
//! Test: `doctor_resume_breaker_tests.rs`.

use std::collections::HashMap;
use std::path::Path;

use crate::core::doctor::{CheckStatus, DoctorCheck};
use crate::session_manager::resume_breaker::{FlapState, ResumeBreakerStore, counter_alert};
use crate::session_manager::store_integrity::validate;

/// The row's name.
const NAME: &str = "resume_breaker";

/// Probe the automatic-resume counter under `fw_root`.
///
/// Why: see the module doc.
/// What: `Ok` when the file is absent (nothing counted yet) or parses as the
/// daemon's `FlapState` map in a writable directory; otherwise `Warn` with
/// [`counter_alert`]'s text plus the sessions it holds.
/// Test: `a_corrupt_resume_counter_warns_and_names_the_held_sessions_14317`,
/// `a_healthy_resume_counter_is_ok_14317`, `an_absent_resume_counter_is_ok_14317`,
/// `a_read_only_counter_directory_warns_14317`.
pub(crate) fn check_resume_breaker(fw_root: &Path) -> DoctorCheck {
    let store = super::store_path(fw_root);
    let path = store.with_file_name(ResumeBreakerStore::FILE_NAME);
    let (read, counted) = match std::fs::read_to_string(&path) {
        Ok(body) => match serde_json::from_str::<HashMap<String, FlapState>>(&body) {
            Ok(map) => (None, Some(map.len())),
            Err(e) => (Some(format!("cannot be parsed ({e})")), None),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
        Err(e) => (Some(format!("cannot be read ({e})")), None),
    };
    let failure = read.or_else(|| path.parent().and_then(unwritable));
    let Some(failure) = failure else {
        let message = match counted {
            Some(n) => format!("{} reads cleanly — {n} session(s) counted", path.display()),
            None => format!(
                "no resume counter yet at {} — no automatic resume has been counted",
                path.display()
            ),
        };
        return DoctorCheck::new(NAME, CheckStatus::Ok, message);
    };
    DoctorCheck::new(
        NAME,
        CheckStatus::Warn,
        format!(
            "{}. {}",
            counter_alert(&path, &failure),
            held_sessions(&store)
        ),
    )
}

/// Why the directory refuses this user's write, or `None` when it does not.
///
/// What: `access(2)` with `W_OK`, which asks without writing. An absent
/// directory is `None`: the daemon's first write creates it.
fn unwritable(dir: &Path) -> Option<String> {
    match nix::unistd::access(dir, nix::unistd::AccessFlags::W_OK) {
        Ok(()) | Err(nix::errno::Errno::ENOENT) => None,
        Err(e) => Some(format!(
            "cannot be written (its directory {} refuses writes: {e})",
            dir.display()
        )),
    }
}

/// The auto-resumable sessions of `store`, each with its hand-resume command.
///
/// What: reads `sessions.json` through the daemon's own `validate`; keeps the
/// records `is_auto_resumable` accepts, sorted by tmux name. A store that is
/// absent or does not load is named, never guessed.
fn held_sessions(store: &Path) -> String {
    let raw = match std::fs::read_to_string(store) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return "No managed session is waiting on an automatic resume.".to_owned();
        }
        Err(e) => return format!("The held sessions cannot be listed: {e}."),
    };
    let Ok(data) = validate(store, &raw) else {
        return "The held sessions cannot be listed: see the `session_store` row.".to_owned();
    };
    let mut held: Vec<_> = data
        .sessions
        .values()
        .filter(|r| !r.state.is_terminal() && r.is_auto_resumable())
        .map(|r| (r.tmux_name.clone(), r.id.to_string()))
        .collect();
    if held.is_empty() {
        return "No managed session is waiting on an automatic resume.".to_owned();
    }
    held.sort();
    let lines: Vec<String> = held
        .iter()
        .map(|(name, id)| format!("{name}: `tm session resume {id}`"))
        .collect();
    format!(
        "Held from automatic resume: {} session(s) — {}",
        held.len(),
        lines.join("; ")
    )
}

#[cfg(test)]
#[path = "doctor_resume_breaker_tests.rs"]
mod doctor_resume_breaker_tests;
