//! The gh shim's per-login GraphQL cooldown stamp and call log (#13083).
//!
//! Why: on a short-window or secondary GraphQL refusal each session's shim
//! decided alone and kept calling, which can extend the block; and nothing
//! counted gh calls per hour (Architect brief 2026-12-09, fix 3).
//! What: shell fragments [`crate::core::gh_session_shim::shim_script`] splices
//! into the generated script. [`cooldown_head`] runs first: it sets the call's
//! class, defines `logcall`, and refuses a GraphQL-backed call while
//! `<shim_root>/<login>.graphql-cooldown` holds a future epoch.
//! [`stamp_write`] runs in the short-window branch and sets that stamp to
//! [`COOLDOWN_SECS`] from now. The stamp is keyed by login only, so every session of
//! that login shares it. Neither file holds a token or a call argument.
//! Test: `gh_shim_cooldown_tests.rs`.

/// How long a secondary refusal pauses GraphQL calls for the login, in seconds.
pub(crate) const COOLDOWN_SECS: u64 = 600;

/// The fixed opening of the shim's refusal line while a cooldown holds.
///
/// Why: `tm wait` and the PR watch must back off until the stamp's epoch, not
/// count the refusal as a probe error.
/// What: the line carries `(epoch N)` ([`crate::core::gh_session_shim::RATE_LIMIT_RESET_EPOCH_OPEN`]),
/// which [`crate::core::gh_rate_limit::classify`] reads as the backoff end.
/// Shell-safe; shares no text with the other refusal markers.
/// Test: `two_sessions_under_one_login_share_the_cooldown`,
/// `classify_reads_the_cooldown_line_as_a_backoff_until_its_epoch`.
pub const GRAPHQL_COOLDOWN_MARKER: &str = "tm: GraphQL gh calls are paused by a shared cooldown";

/// The script's opening for `login`, with `root` the quoted shim root.
///
/// What: sets `class` to `graphql` for `pr`, `issue`, `project` and any `api`
/// call with a `graphql` argument, else `rest`. Defines `logcall <exit>`,
/// which appends `epoch<TAB>login<TAB>class<TAB>exit` to
/// `<root>/calls-<login>.log.<UTC date>`; a new day's file first removes the
/// oldest files so seven remain. A failed append warns on stderr and changes
/// nothing else. For a GraphQL call it then reads the stamp. A future epoch no
/// more than [`COOLDOWN_SECS`] ahead refuses the call in one line naming the
/// UTC time and `(epoch N)`, logs exit 1 and exits 1. A stamp that is
/// unreadable, not digits, over 10 digits (so `test` cannot overflow; #13083
/// critic), or further ahead than that fails closed: the call
/// is refused until the stamp's mtime + [`COOLDOWN_SECS`] (now +
/// [`COOLDOWN_SECS`] when no mtime reads), and the line names the stamp.
/// `login` must already have passed the shim's login check.
/// Test: `two_sessions_under_one_login_share_the_cooldown`,
/// `rest_calls_still_run_during_the_cooldown`,
/// `graphql_calls_resume_after_the_cooldown_expires`,
/// `a_corrupt_stamp_fails_closed_for_600_seconds_from_its_mtime`,
/// `each_call_appends_one_log_line_and_the_lines_count_per_hour`,
/// `an_unwritable_call_log_warns_and_still_runs_the_call`,
/// `the_call_log_keeps_seven_daily_files`.
pub(crate) fn cooldown_head(login: &str, root: &str) -> String {
    let marker = GRAPHQL_COOLDOWN_MARKER;
    format!(
        "root={root}\n\
         stamp=\"$root/{login}.graphql-cooldown\"\n\
         class=rest\n\
         case \"$1\" in\n\
         \x20 pr|issue|project) class=graphql ;;\n\
         \x20 api) for a in \"$@\"; do [ \"$a\" = graphql ] && class=graphql; done ;;\n\
         esac\n\
         logcall() {{\n\
         \x20 log=\"$root/calls-{login}.log.$(date -u +%Y-%m-%d)\"\n\
         \x20 if [ ! -e \"$log\" ]; then\n\
         \x20   n=0\n\
         \x20   for old in \"$root\"/calls-{login}.log.*; do [ -f \"$old\" ] && n=$((n + 1)); done\n\
         \x20   for old in \"$root\"/calls-{login}.log.*; do\n\
         \x20     [ \"$n\" -gt 6 ] || break\n\
         \x20     [ -f \"$old\" ] && rm -f \"$old\" 2>/dev/null && n=$((n - 1))\n\
         \x20   done\n\
         \x20 fi\n\
         \x20 {{ printf '%s\\t%s\\t%s\\t%s\\n' \"$(date +%s)\" '{login}' \"$class\" \"$1\" >>\"$log\"; }} 2>/dev/null ||\n\
         \x20   printf '%s\\n' \"tm: cannot append to the gh call log $log; the call ran anyway.\" >&2\n\
         }}\n\
         if [ \"$class\" = graphql ] && {{ [ -e \"$stamp\" ] || [ -L \"$stamp\" ]; }}; then\n\
         \x20 now=$(date +%s)\n\
         \x20 until=$(cat \"$stamp\" 2>/dev/null) || until=\n\
         \x20 case \"$until\" in ''|*[!0-9]*|???????????*) until= ;; esac\n\
         \x20 [ -n \"$until\" ] && [ \"$until\" -gt $((now + {COOLDOWN_SECS})) ] && until=\n\
         \x20 hint=\n\
         \x20 if [ -z \"$until\" ]; then\n\
         \x20   m=$(stat -c %Y \"$stamp\" 2>/dev/null || stat -f %m \"$stamp\" 2>/dev/null)\n\
         \x20   case \"$m\" in ''|*[!0-9]*|???????????*) until=$((now + {COOLDOWN_SECS})) ;; *) until=$((m + {COOLDOWN_SECS})) ;; esac\n\
         \x20   hint=\" The cooldown stamp $stamp is unreadable or corrupt, so tm holds GraphQL calls until {COOLDOWN_SECS} s after its last change; remove it to resume sooner.\"\n\
         \x20 fi\n\
         \x20 if [ \"$now\" -lt \"$until\" ]; then\n\
         \x20   utc=$(date -u -r \"$until\" '+%Y-%m-%d %H:%M:%S UTC' 2>/dev/null || date -u -d \"@$until\" '+%Y-%m-%d %H:%M:%S UTC' 2>/dev/null)\n\
         \x20   printf '%s\\n' \"{marker} for gh account '{login}' until ${{utc:-an unknown UTC time}} (epoch $until), after a short-window or secondary rate-limit refusal; REST calls still run.$hint tm did not call gh.\" >&2\n\
         \x20   logcall 1\n\
         \x20   exit 1\n\
         \x20 fi\n\
         fi\n"
    )
}

/// The short-window branch's stamp write for `login`, indented for that branch.
///
/// What: writes now + [`COOLDOWN_SECS`] to a temp file beside the stamp and
/// renames it over the stamp, so a reader never sees a half-written epoch.
/// When that fails, or the stamp is a directory, it removes the temp file and
/// prints a line naming the stamp; the call is refused either way.
/// Test: `a_secondary_limit_refusal_stamps_a_600_second_login_cooldown`,
/// `an_unwritable_stamp_refuses_the_call_and_names_the_path`,
/// `the_stamp_holds_only_an_epoch`.
pub(crate) fn stamp_write(login: &str) -> String {
    format!(
        "\x20   until=$(($(date +%s) + {COOLDOWN_SECS}))\n\
         \x20   tmp=\"$stamp.$$.tmp\"\n\
         \x20   if [ -d \"$stamp\" ] || ! {{ printf '%s\\n' \"$until\" >\"$tmp\" && mv -f \"$tmp\" \"$stamp\"; }} 2>/dev/null; then\n\
         \x20     rm -f \"$tmp\" 2>/dev/null\n\
         \x20     printf '%s\\n' \"tm: could not write the GraphQL cooldown stamp $stamp, so other sessions of gh account '{login}' will not back off; tm refused this call.\" >&2\n\
         \x20   fi\n"
    )
}
