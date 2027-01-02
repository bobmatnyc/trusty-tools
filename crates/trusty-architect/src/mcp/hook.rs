//! Whether the hook that guards the Codex threads is in place (#14516).
//!
//! Why: Codex takes a queued message up to 10 s later, or when the thread is
//! opened, and an unpin in between must still stop it. Only Codex can decide at
//! that moment: its hook `UserPromptSubmit` runs before a message becomes a turn.
//! But Codex lets a message pass when a hook is off, not trusted or cannot be
//! started. So nothing may be queued unless our hook is surely there.
//! What: the hook is `codex_hook/guard.sh` with `codex_hook/pin_hook.py`, installed
//! by hand in [`folder`]. [`check_listed`] reads the answer to `hooks/list` for the
//! thread's folder, [`check_files`] compares the two files with the ones built in.
//! Not seen here: a Codex server that loaded the thread before the hook was
//! trusted, or that runs with its hooks off. Codex answers that for no other server.
//! Test: `tests/codex_wake.rs`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::profiles::odict::as_str;
use crate::pyjson_load::{PyInt, PyValue};
use crate::pyval::get;

/// The files of the hook, as they must stand in [`folder`].
const FILES: [(&str, &[u8]); 2] = [
    (GUARD, include_bytes!("codex_hook/guard.sh")),
    ("pin_hook.py", include_bytes!("codex_hook/pin_hook.py")),
];
/// The file Codex starts.
const GUARD: &str = "guard.sh";
/// The guard answers within 16 s; Codex lets a message pass after its own limit.
const MIN_TIMEOUT: i64 = 20;

/// `architect-hook` in the home of Codex: `CODEX_HOME`, else `~/.codex`.
pub(super) fn folder(env: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    set("CODEX_HOME")
        .or_else(|| set("HOME").map(|home| home.join(".codex")))
        .map(|home| home.join("architect-hook"))
        .ok_or_else(|| "neither CODEX_HOME nor HOME is set, so the hook cannot be found".to_owned())
}

/// Why: Codex trusts the command line, not the files behind it.
/// What: both files in `folder` are byte for byte the built-in ones, and the guard
/// can be started.
/// Test: `only_a_ready_hook_sends_a_reply`.
pub(super) fn check_files(folder: &Path) -> Result<(), String> {
    for (name, want) in FILES {
        let path = folder.join(name);
        if !std::fs::read(&path).is_ok_and(|got| got == want) {
            return Err(format!(
                "{} is not the file this program ships",
                path.display()
            ));
        }
        let mode = std::fs::metadata(&path).map_or(0, |m| m.permissions().mode());
        if name == GUARD && mode & 0o100 == 0 {
            return Err(format!("{} cannot be started", path.display()));
        }
    }
    Ok(())
}

/// Why: a hook that is listed but off, not trusted or in the background stops nothing.
/// What: `hooks`, the rows for the thread's folder, hold our guard exactly once, on,
/// trusted (or managed, which needs no trust) and with settings that let it refuse.
/// `None` is a row in another form.
/// Test: `only_a_ready_hook_sends_a_reply`.
pub(super) fn check_listed(hooks: &[PyValue], folder: &Path) -> Option<Result<(), String>> {
    let guard = folder.join(GUARD).display().to_string();
    let mut ours = Vec::new();
    for h in hooks {
        let event = as_str(get(h, "eventName"))?;
        if event == "userPromptSubmit" && as_str(get(h, "command")) == Some(guard.as_str()) {
            ours.push(h);
        }
    }
    let [h] = ours[..] else {
        let n = ours.len();
        return Some(Err(format!(
            "the hook that guards the chats is listed {n} times, not once"
        )));
    };
    let is = |key: &str, want: bool| matches!(get(h, key), Some(PyValue::Bool(b)) if *b == want);
    let long = matches!(get(h, "timeoutSec"),
        Some(PyValue::Int(PyInt::Small(n))) if *n >= MIN_TIMEOUT);
    let wrong = if !is("enabled", true) {
        "is switched off"
    } else if !matches!(as_str(get(h, "trustStatus")), Some("trusted" | "managed")) {
        "is not trusted"
    } else if as_str(get(h, "handlerType")) != Some("command") || !is("async", false) || !long {
        "has other settings"
    } else {
        return Some(Ok(()));
    };
    Some(Err(format!("the hook that guards the chats {wrong}")))
}
