//! `tm hook --pm-guard-shadow`: the minimal pm-guard, in shadow mode (#11431).
//!
//! Why: owner ruling Dwz (option A of the 2026-11-17 brief) replaces the
//! text-matching guard with four fact-based rules, and runs them log-only
//! first so their would-refuse set can be checked against the #8021 record.
//! Owner ruling D0u (#10690) takes rule 1, the trust-anchor rule, out of
//! that: it enforces in every mode, shadow included, and its denies are
//! recorded.
//! What: [`pm_guard_shadow`] reads one `PreToolUse` payload and [`decide_in`]
//! judges it. A rule-1 hit, or any failure to reach a rule-1 answer (unreadable or
//! oversized stdin, non-JSON, no tool name, no home dir, a panic in rule 1),
//! is a refusal: one JSON line is appended to `~/.trusty-mpm/guard/shadow.jsonl`
//! and the prefixed `permissionDecision: "deny"` is printed. Rules 2, 3 and 5
//! ([`rules::observed`]; none for the Architect) only append the line and
//! allow; a failure there allows. The old `--pm-guard` is untouched.
//! #12420: rule 1 clears a `~/Library/LaunchAgents/com.trusty.*.plist` write
//! for the bound Architect's main thread only ([`binding::Binding`]).
//! #12505: GP-055 (#12199), a subagent's by-name `pkill`/`killall`, also
//! enforces in every mode, with the full guard's own reason ([`name_kill`]).
//! A panic in that name-kill check allows the call: guards fail permissive
//! (owner ruling 12-02), as the full guard's floor does. See #12505.
//! #13814 (owner ruling Dqu): GP-005's shared-temp wildcard check enforces in
//! every mode too, for every caller the full guard binds with it
//! ([`wildcard_delete`]); no other GP-005 check does. It fails permissive like
//! GP-055, and a failure there is recorded.
//! Test: `shadow_tests.rs`, `enforce_tests.rs`, `replay_tests.rs`,
//! `tests/tm_hook_pm_guard_shadow_11431.rs`,
//! `tests/tm_hook_pm_guard_shared_temp_13814.rs`.

mod binding;
mod facts;
mod paths;
mod program;
mod rules;
mod rules_git;
mod unread;
mod words;

use std::io::{Read, Write as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use trusty_mpm::core::config::MpmConfig;
use trusty_mpm::core::guard_policy;
use trusty_mpm::core::session_profile;

use crate::commands::misc::hooks_disabled;
use crate::commands::pm_guard_bash::kill_server::name_kill::{
    PROCESS_NAME_KILL_RULE, evaluate_name_kill,
};
use crate::commands::pm_guard_bash::plain_reading;
use crate::commands::pm_guard_bash::worktree_remove::live_root_removal::shared_temp_wildcard::shared_temp_wildcard_refusal;
use crate::commands::pm_guard_fanout::caller_is_subagent;
use crate::commands::pm_guard_floor::pm_unrestricted;
use crate::commands::pm_guard_response::build_pm_guard_deny_response;
use crate::commands::pm_guard_trust_anchor::TRUST_ANCHOR_RULE;

pub(crate) use binding::Binding;
pub(crate) use rules::{GuardEnv, Hit};

/// Largest Bash payload the parser runs on; a larger one is refused unjudged.
const MAX_PAYLOAD: u64 = 1 << 20;
/// Largest payload read at all (a large `Write` body); a larger one is refused.
const MAX_READ: u64 = 64 << 20;
/// The would-refuse log, under the home dir.
const LOG_PATH: &str = ".trusty-mpm/guard/shadow.jsonl";
/// The log size that triggers its one rotation.
const MAX_LOG_BYTES: u64 = 10 << 20;
/// The per-session rule-5 allow list, under the home dir.
const ALLOW_PATH: &str = ".trusty-mpm/guard/shadow.toml";

/// What the hook does with one call (#10690).
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outcome {
    /// No rule fired: exit 0, print nothing.
    Allow,
    /// An observe-only rule (2, 3, 5) fired, or the #13814 check could not
    /// judge: record the line, then allow.
    Record(Value),
    /// Rule 1 fired, or its decision failed: record the line, print a deny.
    Refuse(Value),
    /// A full-guard rule that enforces here too fired: GP-055 (#12505) or
    /// GP-005's shared-temp wildcard check (#13814). Record `line`, print
    /// `reason` under `rule`'s policy. The reason names the command, so it is
    /// never written to the log.
    RefuseShared {
        rule: &'static str,
        line: Value,
        reason: String,
    },
}

/// The hook entry point; always exits 0, prints a deny only on a refusal.
///
/// Why: rules 2, 3 and 5 are still in shadow; rule 1 enforces (#10690, D0u),
/// and so do the two full-guard checks of [`Outcome::RefuseShared`].
/// What: silences the panic message, reads stdin (bounded), runs
/// [`decide_in`] under `catch_unwind` — a panic is a refusal — then records the
/// line and, on [`Outcome::Refuse`], prints the `tm pm-guard:` deny for policy
/// `trust-anchor-write`. A failed log write never changes the decision.
/// Test: `an_r1_write_is_refused_and_recorded`, `an_r1_write_is_refused_and_a_malformed_call_too`.
pub(crate) fn pm_guard_shadow() {
    std::panic::set_hook(Box::new(|_| {}));
    let mut raw = Vec::new();
    let read = std::io::stdin()
        .take(MAX_READ + 1)
        .read_to_end(&mut raw)
        .is_ok();
    let home = dirs::home_dir();
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        // #13814: read once here, so no rule below reads the environment for it.
        let opted_out = hooks_disabled() || pm_unrestricted();
        let raw = read.then_some(&raw[..]);
        decide_in(raw, home.as_deref(), &live_env, opted_out)
    }))
    .unwrap_or_else(|_| Outcome::Refuse(error_line("panic", &raw)));
    let (line, refusal) = match outcome {
        Outcome::Allow => return,
        Outcome::Record(line) => (line, None),
        Outcome::Refuse(line) => {
            let reason = refusal_reason(&line);
            (line, Some((TRUST_ANCHOR_RULE, reason)))
        }
        // #12505, #13814: labelled as the full guard's own deny is.
        Outcome::RefuseShared { rule, line, reason } => (line, Some((rule, reason))),
    };
    // #10690: the deny goes out before the log write, so a log path that
    // stalls or fails can never turn a refusal into a timeout-allow.
    if let Some((rule, reason)) = refusal {
        let deny = build_pm_guard_deny_response(guard_policy::for_rule(rule), &reason);
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{deny}");
        let _ = out.flush();
    }
    if let Some(home) = &home {
        guarded(|| append_log(home, &line));
    }
}

/// Run `f`, swallowing any panic it raises.
pub(crate) fn guarded(f: impl FnOnce()) {
    let _ = catch_unwind(AssertUnwindSafe(f));
}

/// The deny text for a refusal line: the anchor named, or the failure kind.
///
/// #12420: a trusty job plist refusal (`fact.architect_binding`) says only the
/// bound Architect's main thread may write it, and which check this call failed.
/// #8439: a `plutil` in-place rewrite (`fact.in_place`) is refused for every
/// session, so it names `-o` instead.
/// Test: `a_trusty_launch_agent_stays_refused_for_every_other_caller_12420`.
fn refusal_reason(line: &Value) -> String {
    let fact = &line["fact"];
    if let Some(target) = fact["target"].as_str() {
        if fact["in_place"].is_string() {
            return format!(
                "rule 1 refuses `plutil` rewriting `{target}` in place, for every session: an \
                 in-place edit truncated live launchd jobs (#8439). Write to a separate file \
                 with `-o <file>`, then move it into place"
            );
        }
        if let Some(why) = fact["architect_binding"].as_str() {
            return format!(
                "rule 1 (trust anchor) refuses this write to `{target}`: a trusty launchd job \
                 runs outside the guard, so only the bound Architect session's main thread may \
                 write it (#12420), and this call is not: {why}. Make the change from the \
                 Architect session, or ask the operator"
            );
        }
    }
    match fact["target"].as_str() {
        Some(target) => format!(
            "rule 1 (trust anchor) refuses this write to `{target}`; a trust anchor decides \
             whether the guard runs. Ask the operator to make this change"
        ),
        None => format!(
            "rule 1 (trust anchor) could not judge this call ({}), so it is refused \
             (fail-closed)",
            line["fact"]["error"].as_str().unwrap_or("unknown")
        ),
    }
}

/// The refusal line for a call rule 1 could not judge; never the payload text.
fn error_line(kind: &str, raw: &[u8]) -> Value {
    json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "session_id": "",
        "tool": "",
        "rule": "R1",
        "fact": { "error": kind },
        "sha256": hex::encode(Sha256::digest(raw)),
        "unparsed": 0,
        "profile": "unknown",
        "enforced": true,
    })
}

/// The [`Outcome`] for one raw payload.
///
/// Why: kept free of process state so the fail-closed and replay tests drive
/// it. #10690: every arm that cannot reach a rule-1 answer refuses.
/// What: `raw = None` (stdin unreadable), no `home`, a payload over
/// [`MAX_READ`], non-JSON, no string `tool_name`, a Bash payload over
/// [`MAX_PAYLOAD`], or a panic in `make_env` or rule 1 → [`Outcome::Refuse`]
/// with `fact.error`. A rule-1 [`Hit`] → [`Outcome::Refuse`]. Otherwise an
/// observe-only hit → [`Outcome::Record`]; none, or a panic there → allow.
/// A line is `{ts, session_id, tool, rule, fact, sha256, unparsed, profile,
/// enforced}`; the command text itself is never logged, only its SHA-256.
/// `opted_out` lifts the #13814 check only ([`wildcard_delete`]).
/// Test: `an_r1_write_is_refused_and_recorded`,
/// `every_rule1_error_arm_refuses`, `no_stdin_or_no_home_refuses`,
/// `observe_only_rules_record_and_allow`,
/// `a_wildcard_check_with_no_command_is_recorded_and_allowed_13814`.
pub(crate) fn decide_in(
    raw: Option<&[u8]>,
    home: Option<&Path>,
    make_env: &dyn Fn(&Value, &Path) -> GuardEnv,
    opted_out: bool,
) -> Outcome {
    let refuse = |kind: &str| Outcome::Refuse(error_line(kind, raw.unwrap_or_default()));
    let Some(raw) = raw else {
        return refuse("stdin_unreadable");
    };
    let Some(home) = home else {
        return refuse("no_home_dir");
    };
    if raw.len() as u64 > MAX_READ {
        return refuse("oversized");
    }
    let Ok(payload) = serde_json::from_slice::<Value>(raw) else {
        return refuse("unparseable");
    };
    let Some(tool) = payload["tool_name"].as_str() else {
        return refuse("no_tool_name");
    };
    if tool == "Bash" && raw.len() as u64 > MAX_PAYLOAD {
        return refuse("oversized");
    }
    let input = &payload["tool_input"];
    let decided = catch_unwind(AssertUnwindSafe(|| {
        let env = make_env(&payload, home);
        rules::r1_decide(tool, input, &env).map(|(r1, facts)| (env, r1, facts))
    }));
    let (env, r1, facts) = match decided {
        Ok(Ok(decided)) => decided,
        Ok(Err(kind)) => return refuse(kind),
        Err(_) => return refuse("panic"),
    };
    let line = |hit: Hit, unparsed: usize, enforced: bool| {
        log_line(&payload, tool, input, &env, hit, unparsed, enforced)
    };
    let unparsed = facts.as_ref().map_or(0, |f| f.unparsed);
    if let Some(hit) = r1 {
        return Outcome::Refuse(line(hit, unparsed, true));
    }
    // #12505: GP-055 enforces for a subagent in shadow mode, as rule 1 does.
    if let Some(reason) = name_kill(tool, input, &payload) {
        let hit = Hit {
            rule: PROCESS_NAME_KILL_RULE,
            fact: json!({ "policy": "GP-055" }),
        };
        return Outcome::RefuseShared {
            rule: PROCESS_NAME_KILL_RULE,
            line: line(hit, unparsed, true),
            reason,
        };
    }
    // #13814: the shared-temp wildcard check enforces here for every caller.
    let wildcard = |fact: Value| Hit {
        rule: guard_policy::DESTRUCTIVE_DELETE.rule,
        fact,
    };
    let verdict = if opted_out {
        Ok(None)
    } else {
        wildcard_delete(tool, input, &env.cwd, &shared_temp_wildcard_refusal)
    };
    match verdict {
        Ok(None) => {}
        Ok(Some(reason)) => {
            let hit = wildcard(json!({ "policy": guard_policy::DESTRUCTIVE_DELETE.id }));
            return Outcome::RefuseShared {
                rule: hit.rule,
                line: line(hit, unparsed, true),
                reason,
            };
        }
        // Owner ruling 12-02: a check that cannot judge allows, on the record.
        Err(kind) => {
            let policy = guard_policy::DESTRUCTIVE_DELETE.id;
            let hit = wildcard(json!({ "policy": policy, "error": kind }));
            return Outcome::Record(line(hit, unparsed, false));
        }
    }
    let observed = facts.and_then(|f| {
        catch_unwind(AssertUnwindSafe(|| rules::observed(&f, &env)))
            .ok()
            .flatten()
    });
    match observed {
        Some(hit) => Outcome::Record(line(hit, unparsed, false)),
        None => Outcome::Allow,
    }
}

/// [`decide_in`] for a caller with no opt-out, whatever this process's
/// environment holds (#13814).
///
/// Test: `a_wildcard_check_with_no_command_is_recorded_and_allowed_13814`.
#[cfg(test)]
pub(crate) fn decide(
    raw: Option<&[u8]>,
    home: Option<&Path>,
    make_env: &dyn Fn(&Value, &Path) -> GuardEnv,
) -> Outcome {
    decide_in(raw, home, make_env, false)
}

/// The recorded line of a call [`decide`] judged, or `None` when it allowed.
///
/// Test: `a_would_refuse_logs_one_line_without_the_command_text`.
#[cfg(test)]
pub(crate) fn judge(
    raw: &[u8],
    home: &Path,
    make_env: &dyn Fn(&Value, &Path) -> GuardEnv,
) -> Option<Value> {
    match decide(Some(raw), Some(home), make_env) {
        Outcome::Allow => None,
        Outcome::Record(line) | Outcome::Refuse(line) => Some(line),
        Outcome::RefuseShared { line, .. } => Some(line),
    }
}

/// The GP-055 refusal for a subagent's by-name kill, or `None` (#12505).
///
/// Why: the full `--pm-guard` refuses it as a floor (#12199), but a project
/// that wires only the shadow hook let an agent's `pkill -f 'sleep 60'` end
/// other sessions' wait loops (2026-12-02).
/// What: a `Bash` call from a subagent ([`caller_is_subagent`]: a payload
/// `agent_id` or the sub-agent env var), judged by the floor's own
/// [`evaluate_name_kill`], so the reason is the full guard's. A main-session
/// call is never judged. A panic in the judge allows (the rule fails
/// permissive, ruling 12-02).
/// Test: `shadow_refuses_a_subagent_pattern_kill_with_gp055_12505`,
/// `a_subagent_name_kill_is_refused_with_the_floor_reason_12505`.
fn name_kill(tool: &str, input: &Value, payload: &Value) -> Option<String> {
    if tool != "Bash" || !caller_is_subagent(payload) {
        return None;
    }
    let command = input["command"].as_str()?;
    let session = payload["session_id"].as_str();
    catch_unwind(AssertUnwindSafe(|| evaluate_name_kill(command, session)))
        .ok()
        .flatten()
}

/// The GP-005 shared-temp wildcard refusal, `None` to allow, or `Err` naming
/// why the check could not judge (#13814).
///
/// Why: the full `--pm-guard` refuses `rm -f /tmp/abc-*`, which deletes other
/// sessions' files, but `[pm_guard] enabled = false` turned that off.
/// What: a `Bash` command judged by `rule`, the full guard's own function, over
/// the same readings. It binds the PM, the Architect and every subagent. The
/// opt-outs that lift it in the full guard ([`hooks_disabled`],
/// [`pm_unrestricted`]) lift it here: [`decide_in`] skips this then. `Err` is
/// `no_command` (no string command) or `panic`; the caller allows both.
/// Test: `shadow_refuses_a_wildcard_delete_with_the_full_guard_off_13814`,
/// `both_guards_exempt_the_same_callers_13814`,
/// `a_panic_in_the_wildcard_check_never_refuses_13814`.
fn wildcard_delete(
    tool: &str,
    input: &Value,
    cwd: &Path,
    rule: &dyn Fn(&str, &Path) -> Option<String>,
) -> Result<Option<String>, &'static str> {
    if tool != "Bash" {
        return Ok(None);
    }
    let command = input["command"].as_str().ok_or("no_command")?;
    catch_unwind(AssertUnwindSafe(|| {
        plain_reading::judge(command, |reading| rule(reading, cwd))
    }))
    .map_err(|_| "panic")
}

/// One log line for a [`Hit`].
fn log_line(
    payload: &Value,
    tool: &str,
    input: &Value,
    env: &GuardEnv,
    hit: Hit,
    unparsed: usize,
    enforced: bool,
) -> Value {
    let subject = input["command"]
        .as_str()
        .or_else(|| input["file_path"].as_str())
        .or_else(|| input["notebook_path"].as_str())
        .unwrap_or("");
    json!({
        "ts": chrono::Utc::now().to_rfc3339(),
        "session_id": payload["session_id"].as_str().unwrap_or(""),
        "tool": tool,
        "rule": hit.rule,
        "fact": hit.fact,
        "sha256": hex::encode(Sha256::digest(subject.as_bytes())),
        "unparsed": unparsed,
        "profile": if env.architect { "architect" } else { "pm" },
        // #10690: rule 1, GP-055 and the #13814 check refuse; the rest record.
        "enforced": enforced,
    })
}

/// The [`GuardEnv`] of a live hook call.
///
/// What: the payload `cwd` (else the process cwd), `CLAUDE_PROJECT_DIR`,
/// the profile from [`session_profile::hook_profile`] and this session's
/// rule-5 allow list from `~/.trusty-mpm/guard/shadow.toml`
/// (`[r5_allow] "<session_id>" = ["<argv prefix>", ...]`, empty by default).
fn live_env(payload: &Value, home: &Path) -> GuardEnv {
    let cwd = payload["cwd"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("/"));
    let profile = session_profile::hook_profile(
        std::env::var_os(session_profile::SESSION_PROFILE_ENV),
        std::env::var_os(session_profile::PROJECT_DIR_ENV),
        MpmConfig::load_default,
    );
    let session = payload["session_id"].as_str().unwrap_or("");
    GuardEnv {
        home: home.to_path_buf(),
        project_dir: session_profile::hook_project_dir(std::env::var_os(
            session_profile::PROJECT_DIR_ENV,
        )),
        cwd,
        r5_allow: r5_allow(&home.join(ALLOW_PATH), session),
        architect: profile.is_architect(),
        // #12420: the process-bound check, run only for a trusty job plist hit.
        binding: Binding::live(payload),
    }
}

/// This session's rule-5 allow list; an absent or unreadable file is empty.
pub(crate) fn r5_allow(path: &Path, session: &str) -> Vec<String> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<toml::Value>(&text).ok())
        .and_then(|v| v.get("r5_allow")?.get(session)?.as_array().cloned())
        .map(|a| {
            a.iter()
                .filter_map(|e| e.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Append `line` to the log; best effort, a failure is dropped.
///
/// Why: the log names paths and repos a session touched, so only the user
/// may read it, and a runaway session must not fill the disk (#11431 review).
/// What: the directory is created 0700 and the file 0600 (an existing file is
/// re-tightened to 0600). Past [`MAX_LOG_BYTES`] the file rotates once to
/// `shadow.jsonl.1`, replacing an older `.1`. The open uses `O_NOFOLLOW`
/// and `O_NONBLOCK` and writes only to a regular file, so a planted symlink
/// is never followed and a planted FIFO never blocks (#10690). Every error
/// is dropped.
/// Test: `the_log_is_private_and_rotates_at_the_cap`, `an_unwritable_log_is_dropped`,
/// `a_symlink_at_the_log_path_is_not_followed`, `a_fifo_at_the_log_path_never_blocks`.
pub(crate) fn append_log(home: &Path, line: &Value) {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
    let path = home.join(LOG_PATH);
    let Some(dir) = path.parent() else { return };
    if std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .is_err()
    {
        return;
    }
    match std::fs::symlink_metadata(&path) {
        // #10690: only a regular file (or none yet) is ever opened.
        Ok(m) if !m.is_file() => return,
        Ok(m) if m.len() > MAX_LOG_BYTES => {
            let _ = std::fs::rename(&path, path.with_extension("jsonl.1"));
        }
        _ => {}
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        // #11431: a symlink planted at the log path is never followed.
        // #10690: a FIFO swapped in after the check fails the open, never blocks.
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path);
    if let Ok(mut f) = file
        && f.metadata().is_ok_and(|m| m.is_file())
    {
        let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        let _ = writeln!(f, "{line}");
    }
}

#[cfg(test)]
#[path = "shadow_tests.rs"]
mod shadow_tests;

#[cfg(test)]
#[path = "replay_tests.rs"]
mod replay_tests;

#[cfg(test)]
#[path = "enforce_tests.rs"]
mod enforce_tests;
