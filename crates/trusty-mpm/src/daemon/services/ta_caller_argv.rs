//! The argv pin of the `ta` caller proof (#13316 S0, Architect D2).
//!
//! Why: the exe and identity pins prove the peer runs the real `ta` binary,
//! but `ta` has many subcommands. Only the `ask-daemon` role may send a
//! result, so a `ta ask` run by a model tool, or a subcommand that later
//! gains the client, is refused. argv pins the ROLE only. It is no defence
//! against a same-user attacker, who can start `ta ask-daemon` themselves;
//! the argv is written by whoever spawns the process. Nor does a passing
//! argv show that `ta` wrote the request bytes: a connecting process can
//! fork a child that keeps the socket fd, then exec `ta ask-daemon x` in
//! its own pid. The proof's guarantee, and the accepted gap that no channel
//! binding closes, are in the `ta_caller_proof` module doc. See #13316.
//! What: [`ta_argv_ok`] over the kernel-read argv (macOS `KERN_PROCARGS2`,
//! Linux `/proc/<pid>/cmdline`, both read by trusty-secrets'
//! `OsProcessTable::argv`): exactly three arguments, `argv[1]` is
//! `ask-daemon`, `argv[2]` (the instance id) is not empty, and `argv[0]` is
//! absolute and resolves to the pinned exe.
//! Test: `a_peer_running_ta_ask_is_refused`,
//! `argv0_must_resolve_to_the_pinned_exe`,
//! `an_empty_ask_daemon_id_is_refused`,
//! `a_recheck_after_the_argv_changed_is_refused_caller_unproven`.

use std::path::{Path, PathBuf};

/// The one `ta` subcommand allowed to call the result routes.
pub const TA_ROLE: &str = "ask-daemon";

/// `Ok` when `argv` is `<pinned_exe> ask-daemon <id>`.
///
/// Why: see the module doc; the spawn shape is `<current_exe> ask-daemon <id>`
/// (trusty-assistants `ask/daemon/client.rs`).
/// What: exactly three arguments; `argv[1] == "ask-daemon"`; `argv[2]` not
/// empty; `argv[0]` absolute and equal to `pinned_exe`, or with the same
/// file name and `canonical` resolving it to `pinned_exe`. `Err` names the
/// failed rule. `canonical` is the filesystem seam; it runs only when the
/// text differs.
/// Test: `a_peer_running_ta_ask_is_refused`,
/// `argv0_must_resolve_to_the_pinned_exe`,
/// `an_empty_ask_daemon_id_is_refused`.
pub fn ta_argv_ok(
    argv: &[String],
    pinned_exe: &Path,
    canonical: impl Fn(&Path) -> Result<PathBuf, String>,
) -> Result<(), String> {
    let [argv0, role, id] = argv else {
        return Err(format!(
            "the peer has {} arguments, not the 3 of `ta {TA_ROLE} <id>`",
            argv.len()
        ));
    };
    if role != TA_ROLE {
        return Err(format!("argv[1] is {role:?}, not {TA_ROLE:?}"));
    }
    // #13316: `ta ask-daemon ""` names no instance.
    if id.is_empty() {
        return Err("argv[2], the ask-daemon instance id, is empty".to_string());
    }
    let arg0 = Path::new(argv0);
    if !arg0.is_absolute() {
        return Err(format!("argv[0] {argv0:?} is not an absolute path"));
    }
    // See trusty-browser peer_darwin.rs `argv0_is`: compare text first and
    // canonicalise (which may touch a peer-chosen path) only when it differs.
    if arg0 == pinned_exe {
        return Ok(());
    }
    if arg0.file_name() != pinned_exe.file_name() {
        return Err(format!(
            "argv[0] {argv0:?} does not name {}",
            pinned_exe.display()
        ));
    }
    match canonical(arg0) {
        Ok(resolved) if resolved == pinned_exe => Ok(()),
        Ok(resolved) => Err(format!(
            "argv[0] {argv0:?} resolves to {}, not {}",
            resolved.display(),
            pinned_exe.display()
        )),
        Err(why) => Err(format!("argv[0] {argv0:?} does not resolve: {why}")),
    }
}
