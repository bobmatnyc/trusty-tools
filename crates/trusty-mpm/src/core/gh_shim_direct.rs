//! How the gh shim ends an unbuffered gh call: a tty stdout, a `--watch` or
//! `run watch` call, or a failed `mktemp` (#13083).
//!
//! Why: these calls used to `exec` gh, so the caller saw gh's own exit and
//! signals reached gh directly. #13083 runs gh as a child instead, so the call
//! log gets the exit code. The caller must still see what it saw under
//! `exec`, gh must still get the signal, and no gh may be orphaned.
//! What: [`DIRECT_FNS`] defines two shell functions for
//! [`crate::core::gh_session_shim`]'s tail. `mirror <status>` logs the call and
//! ends the shim as gh ended: a gh killed by HUP, INT, QUIT, KILL, PIPE or TERM
//! makes the shim kill itself with that signal (its parent sees
//! `WIFSIGNALED`); any other status is the shim's exit code. `reap_direct
//! <signal>` is the HUP, INT and TERM trap.
//! Limit: POSIX `sh` starts a background child with INT ignored, and no shell
//! can undo that for the child (checked on macOS `sh`, `dash` and `bash`). A gh
//! that installs its own INT handler (Go's `signal.Notify`, which replaces an
//! inherited ignore) still gets a terminal Ctrl-C itself, since it shares the
//! shim's process group. A gh with no INT handler is ended by the TERM below.
//! Test: `gh_shim_direct_tests.rs`.

/// The shim's `mirror` and `reap_direct` functions (#13083).
///
/// What: `reap_direct HUP|TERM` forwards that signal to gh at once.
/// `reap_direct INT` sends gh nothing for a 0.6 s grace, so a gh handling the
/// terminal's own Ctrl-C (restoring the screen after `run watch`) is not
/// raced. Then it sends INT, then TERM after another 0.6 s. Every path sends
/// KILL 5 s after its last signal: 25 sleeps of 0.2 s, 1 s each where `sleep`
/// takes no fraction. It waits for gh, stops the watchdog and logs gh's wait
/// status once. A gh that exited by itself passes its code on. A gh killed by
/// any signal makes the shim kill itself with the signal it received, so a
/// Ctrl-C still stops a calling shell loop. With no gh forked yet it kills
/// itself with that signal at once.
/// Test: `a_term_or_hup_to_a_watch_call_reaps_gh_and_the_shim_dies_by_it`,
/// `an_int_to_a_watch_call_reaps_gh_and_the_shim_dies_by_int`,
/// `an_int_leaves_gh_its_grace_and_no_term_races_its_handler`,
/// `a_gh_killed_by_a_signal_makes_the_shim_die_by_the_same_signal`.
pub(crate) const DIRECT_FNS: &str = "mirror() {\n\
     \x20 logcall \"$1\"\n\
     \x20 if [ \"$1\" -gt 128 ]; then\n\
     \x20   case $(($1 - 128)) in 1|2|3|9|13|15) trap - HUP INT TERM; kill -$(($1 - 128)) $$ ;; esac\n\
     \x20 fi\n\
     \x20 exit \"$1\"\n\
     }\n\
     pause() { n=0; while [ \"$n\" -lt \"$1\" ]; do sleep 0.2 || sleep 1; n=$((n + 1)); done; }\n\
     reap_direct() {\n\
     \x20 exec 2>/dev/null\n\
     \x20 c=${child:-$!}\n\
     \x20 s=\n\
     \x20 if [ -n \"$c\" ]; then\n\
     \x20   if [ \"$1\" = INT ]; then\n\
     \x20     (pause 3; kill -INT \"$c\"; pause 3; kill -TERM \"$c\"; pause 25; kill -KILL \"$c\") >/dev/null 2>&1 &\n\
     \x20   else\n\
     \x20     kill -\"$1\" \"$c\"\n\
     \x20     (pause 25; kill -KILL \"$c\") >/dev/null 2>&1 &\n\
     \x20   fi\n\
     \x20   dog=$!\n\
     \x20   wait \"$c\"\n\
     \x20   s=$?\n\
     \x20   kill \"$dog\"\n\
     \x20   logcall \"$s\"\n\
     \x20   [ \"$s\" -gt 128 ] || exit \"$s\"\n\
     \x20 fi\n\
     \x20 trap - HUP INT TERM\n\
     \x20 kill -\"$1\" $$\n\
     \x20 exit \"${s:-1}\"\n\
     }\n";
