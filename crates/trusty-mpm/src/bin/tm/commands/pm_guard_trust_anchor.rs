//! The trust-anchor write floor of `tm hook --pm-guard` (#8878, D4 and D8).
//!
//! Why: `~/.trusty-mpm/config.toml` holds the operator's grants — the
//! `[supervisor] projects` allowlist that makes a session the Architect — so a
//! session able to write it can grant itself anything the file grants. Owner
//! ruling 2026-09-29 (issue #8878): the trust anchors are that file plus
//! `~/.trusty-mpm/twin/armed/*.json` while such files still exist; the
//! Architect session may write them, no PM and no agent may; and the floor
//! holds under `TRUSTY_MPM_PM_UNRESTRICTED` and `TRUSTY_MPM_DISABLE_HOOKS`.
//! Ruling A (#8878, 2026-09-29) makes the Architect identity process-bound,
//! and adds its launch records, `~/.trusty-mpm/architect-launch/`, as an anchor.
//! What: [`deny_trust_anchor_write`] runs [`evaluate`] and prints the deny.
//! [`evaluate`] reads the call's writes — the edit tools' target, or for `Bash`
//! the classifier plus the `cp`/`mv`/`ln`/`install`/`sed -i` destinations and
//! the sources of `ln`, `mv`, `cp -l` and `cp -s` ([`anchor_writes`]) — and
//! allows a call that writes nothing. It then allows the Architect's main
//! thread ([`architect_main_thread`], the one identity predicate): the
//! `claude` `tm fleet init` launched, matched on PID and start time, not an
//! environment claim. Every other writer is denied when a target or source
//! resolves, symlinks and hard links followed, to an anchor or to a directory
//! above one — which includes `twin/` and `twin/armed/` whether or not a record
//! is live — or to anything under `architect-launch/`. Anchor names and the
//! `.json` and `.architect` extensions compare ASCII case-insensitively, as
//! APFS does.
//! #9815: the channel question table's files are anchors too, and bind the
//! Architect's main thread as well (`pm_guard_trust_anchor_questions.rs`).
//! #11821 P3: the `.trusty-mpm` anchors are guarded under `$HOME` and under the
//! configured config dir, `install.toml` is an anchor, and a config dir that
//! does not resolve denies every write (`pm_guard_trust_anchor_roots.rs`).
//! #8878 PR2a: the Architect's main thread writes an anchor only with a live
//! presence grant (`pm_guard_presence::presence_gate`); without one it is
//! denied with the `tm presence local` remedy, never asked.
//! FAIL-CLOSED (Q4/Q5): an unknown home, a config location that does not
//! resolve, a target that does not resolve, a target after a `cd` whose file
//! name could name an anchor, a glob or expansion target whose literal
//! directory is an anchor's or cannot be placed and whose spelling could name
//! one (#12419, `pm_guard_trust_anchor_pattern.rs`), an unplaceable write
//! (including a Q2 verb run by `xargs`), and an identity that cannot be
//! established are each a deny. An arming directory that does not resolve
//! fences the `twin/` tree only, not every write. The caller reads stdin before
//! the bypass variables, so neither one decides an unreadable payload: #13758
//! allows and logs it in a stamped PM or agent session, and denies it otherwise.
//! A literal relative write is judged in each directory a `cd`, `env -C` or
//! `sudo -D` spells as well (`pm_guard_trust_anchor_work_dir.rs`).
//! Limit: after a `cd`, a relative path has no one base, so `cd X && cp Y .`
//! is denied for every session but the Architect's main thread: `.` could be
//! `~/.trusty-mpm`, and the guard does not evaluate the `cd`. Spell the
//! destination as an absolute path instead.
//! Residual: writers outside Q2 (`dd`, `rsync`, interpreters, `find -exec`)
//! and a write from an executed script file (#8879) are not seen.
//! Test: `pm_guard_trust_anchor_tests.rs`; end to end in
//! `tests/tm_hook_pm_guard_trust_anchor_8878.rs`.

use std::cell::LazyCell;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
// #11821 P3: the root anchors moved to `roots`; the tests still name these.
#[cfg(test)]
use trusty_mpm::core::architect_launch::{self, ARCHITECT_DIR};
use trusty_mpm::core::config::MpmConfig;
use trusty_mpm::core::session_profile;
use trusty_mpm::core::twin_arming;
#[cfg(test)]
use trusty_mpm::core::twin_arming::ARMED_DIR;
use trusty_mpm::core::twin_identity::ClaudeProcess;

use crate::commands::env_file_grant::GRANT_DIR;
use crate::commands::misc::SUB_AGENT_ENV;
use crate::commands::pm_guard::{EDIT_TOOLS, edit_tool_target_path};
use crate::commands::pm_guard_architect_reason::{
    NotArchitect, architect_main_thread, with_identity,
};
use crate::commands::pm_guard_bash::{
    AnchorWrite, UnplaceableWrite, anchor_writes, body_reading, opaque_dest, plain_reading,
};
use crate::commands::pm_guard_deny_log::DenyContext;
use crate::commands::pm_guard_presence::{BRIDGE_ENV, KeyLookup, presence_gate};
use crate::commands::pm_guard_refusal::refuse;
use crate::commands::pm_guard_text_clock::outside;
use crate::commands::pm_guard_trust_anchor_paths::{
    FileId, Placed, Resolved, dequote, file_id, has_shell_pattern, is_json, place, resolve,
    same_ci, starts_with_ci,
};
use trusty_mpm::core::guard_policy;

/// The rule name recorded with each deny.
pub(crate) const TRUST_ANCHOR_RULE: &str = "trust-anchor-write";

/// The `~/.trusty-mpm` root, relative to the home directory.
pub(crate) const ANCHOR_ROOT: &str = ".trusty-mpm";

/// The config anchor, under [`ANCHOR_ROOT`].
pub(super) const CONFIG_ANCHOR: &str = "config.toml";

/// The hook's ambient inputs, injectable so every fail-closed arm is testable.
#[derive(Debug, Clone, Default)]
pub(crate) struct HookEnv {
    /// The home directory; `None` when unknown or not absolute.
    pub(crate) home: Option<PathBuf>,
    /// Whether `CLAUDE_MPM_SUB_AGENT` is set.
    pub(crate) sub_agent: bool,
    /// `TRUSTY_MPM_SESSION_PROFILE`, the #8453 launch stamp.
    pub(crate) stamp: Option<OsString>,
    /// `CLAUDE_PROJECT_DIR`, the session's launch directory.
    pub(crate) project_dir: Option<OsString>,
    /// The hook's nearest `claude` ancestor, read only when needed.
    pub(crate) claude: ClaudeLookup,
    /// #8878 PR2a: the presence-grant key, read only for a grant on disk.
    pub(crate) presence_key: KeyLookup,
    /// #8878 PR2a: whether `CLAUDE_CODE_BRIDGE_SESSION_ID` is set (a hint).
    pub(crate) bridge: bool,
}

impl HookEnv {
    /// This process's inputs. The home is `dirs::home_dir`, the directory
    /// `MpmConfig::load_default` reads, so the anchor is the file it loads.
    pub(crate) fn ambient() -> Self {
        let home = dirs::home_dir().filter(|home| home.is_absolute());
        Self {
            presence_key: KeyLookup::live(home.as_deref()),
            home,
            sub_agent: std::env::var_os(SUB_AGENT_ENV).is_some(),
            stamp: std::env::var_os(session_profile::SESSION_PROFILE_ENV),
            project_dir: std::env::var_os(session_profile::PROJECT_DIR_ENV),
            claude: ClaudeLookup::live(),
            bridge: std::env::var_os(BRIDGE_ENV).is_some_and(|v| !v.is_empty()),
        }
    }
}

/// The lookup of the hook's nearest `claude` ancestor (#8878, ruling A).
///
/// Why: the walk spawns `ps`, so it runs only for a write that could be the
/// Architect's; a test injects a process table instead.
/// What: a shared closure. [`Default`] is fail-closed: it reports that no
/// process table was supplied.
#[derive(Clone)]
pub(crate) struct ClaudeLookup(Arc<ClaudeLookupFn>);

/// The closure a [`ClaudeLookup`] runs.
type ClaudeLookupFn = dyn Fn() -> Result<Option<ClaudeProcess>, String> + Send + Sync;

impl ClaudeLookup {
    /// A lookup running `f`.
    pub(crate) fn new(
        f: impl Fn() -> Result<Option<ClaudeProcess>, String> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(f))
    }

    /// The walk from this process over the live process table.
    fn live() -> Self {
        Self::new(|| twin_arming::nearest_claude_ancestor(std::process::id()))
    }

    /// Run the lookup.
    pub(crate) fn get(&self) -> Result<Option<ClaudeProcess>, String> {
        (self.0)()
    }
}

impl Default for ClaudeLookup {
    fn default() -> Self {
        Self::new(|| Err("no process table was supplied".to_owned()))
    }
}

impl std::fmt::Debug for ClaudeLookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ClaudeLookup")
    }
}

/// Deny a trust-anchor write: audit it, print the deny, and return `true`.
///
/// Why: `pm_guard` calls this on its guarded path; the bypass path reaches
/// [`evaluate`] through `pm_guard_floor`.
/// What: [`evaluate`] over the ambient inputs and the user config; `false`
/// (nothing printed) when it allows.
/// Test: `the_floor_denies_an_anchor_write_under_each_bypass`.
pub(crate) async fn deny_trust_anchor_write(url: &str, payload: &Value) -> bool {
    let Some(reason) = evaluate(payload, &HookEnv::ambient(), MpmConfig::load_default) else {
        return false;
    };
    // #10641: GP-006; its rule is `TRUST_ANCHOR_RULE`.
    let refused = DenyContext::from_payload(url, payload);
    refuse(&refused, &guard_policy::TRUST_ANCHOR_WRITE, &reason).await;
    true
}

/// The trust-anchor verdict for one `PreToolUse` payload: `Some(reason)` denies.
///
/// Why/What: see the module doc. `config` is read only when the launch stamp
/// says supervisor. #9815: the Architect's main thread is still judged
/// against the question table ([`questions::questions_verdict`]). The
/// payload `cwd` places a relative path; with no `cwd` a relative path cannot
/// be placed.
/// Test: `an_edit_tool_write_to_the_anchor_is_denied`,
/// `the_architect_main_thread_may_write_the_anchor`,
/// `an_unknown_home_denies_every_write`.
/// #14108: a Bash command is judged as 2.0.0 read it, then with its bodies
/// read, then with every place a body may start read, then with a brace also
/// read as an argument; the first refusal wins, and the identity check runs at
/// most once. The passes after the first refuse only what `body_reading`'s
/// ruling names. All of it runs once per reading of the command (`plain_reading`).
/// Test: `an_anchor_write_in_a_body_is_denied_14108`,
/// `an_unlisted_form_hides_no_anchor_write_14108`.
pub(crate) fn evaluate(
    payload: &Value,
    env: &HookEnv,
    config: impl FnOnce() -> MpmConfig,
) -> Option<String> {
    // #13887: the rule's text work counts on the deadline's text clock.
    let _text = crate::commands::pm_guard_text_clock::stretch();
    let tool_name = payload.get("tool_name").and_then(Value::as_str)?;
    // #13887: launch records, processes and config: off the text clock.
    let identity = LazyCell::new(|| outside(|| architect_main_thread(payload, env, config)));
    plain_reading::judge_payload(payload, |payload| {
        let command = payload
            .pointer("/tool_input/command")
            .and_then(Value::as_str);
        let judge = || evaluate_as_read(payload, env, tool_name, command, &|| *identity);
        let plain = judge();
        let Some(command) = command.filter(|_| plain.is_none() && tool_name == "Bash") else {
            return plain;
        };
        body_reading::in_bodies(command, judge)
            .or_else(|| body_reading::in_unread_bodies(command, judge))
            .or_else(|| body_reading::in_operands(command, judge))
            .or_else(|| body_reading::in_unread_operands(command, judge))
    })
}

/// [`evaluate`] in the body reading in force (#14108).
fn evaluate_as_read(
    payload: &Value,
    env: &HookEnv,
    tool_name: &str,
    command: Option<&str>,
    identity: &dyn Fn() -> Result<(), NotArchitect>,
) -> Option<String> {
    let writes = call_writes(tool_name, payload.get("tool_input"))?;
    let cwd = payload.get("cwd").and_then(Value::as_str).map(Path::new);
    // #8454 D2: the project-settings content rule binds the Architect too.
    if let Some(reason) = egress::project_settings_verdict(
        tool_name,
        payload.get("tool_input"),
        &writes,
        cwd,
        env.home.as_deref(),
    ) {
        return Some(reason);
    }
    // #8433: a live channel taint binds every session, the Architect included.
    // #13033: the taint, presence and question-table rules read a script
    // argument as any text.
    let read = || match command.filter(|_| tool_name == "Bash") {
        Some(command) => body_reading::as_read(AnchorWrite::with_arguments(command)),
        None => writes.clone(),
    };
    if let Some(reason) = taint::taint_verdict(read, cwd, env.home.as_deref()) {
        return Some(reason);
    }
    // #8878: the ONE identity decision; an identity ruling swaps this call only.
    // #8878 PR-I: the deny names the identity check that failed.
    let Err(why) = identity() else {
        // #8878 PR2a: the Architect's anchor write needs a live presence grant.
        // #13033: a destination the guard does not read needs the grant too.
        let anchor = decide(read(), cwd, env.home.as_deref(), command, true);
        // #13887: the presence check reads the key store, off the text clock.
        if let Some(reason) =
            anchor.and_then(|anchor| outside(|| presence_gate(anchor, payload, env)))
        {
            return Some(reason);
        }
        // #9815: the question table binds the Architect too, taint or none.
        return questions::questions_verdict(&read(), cwd, env.home.as_deref());
    };
    decide(writes, cwd, env.home.as_deref(), command, false)
        // #12322 (ruling A): a destination the guard cannot resolve is refused.
        // #14108: only as 2.0.0 reads the command.
        .or_else(|| {
            let command = command.filter(|_| !body_reading::reads_bodies());
            command.and_then(opaque_dest)
        })
        .map(|reason| with_identity(reason, why))
}

/// Whether the call comes from the Architect session's main thread.
///
/// Why: ruling Q1 lets the Architect write the anchors and no agent. The
/// environment alone is spoofable, so ruling A (#8878, 2026-09-29) binds the
/// Architect to the `claude` process `tm fleet init` launched; a subagent of
/// it is an agent.
/// What: `true` only when ALL hold, cheapest first: the thread is the main
/// thread; [`session_profile::hook_profile`] resolves the supervisor (stamp,
/// `CLAUDE_PROJECT_DIR`, the project's `.trusty-mpm.toml` and the user-level
/// allowlist agree); and
/// [`is_launched_architect`](trusty_mpm::core::architect_launch::is_launched_architect)
/// matches the hook's nearest `claude` ancestor to a launch record on PID,
/// start time and project. Any missing or unreadable input is `false`. #8878 PR-I: a
/// wrapper over [`architect_main_thread`], which names the check that failed.
/// Test: `the_architect_main_thread_may_write_the_anchor`,
/// `an_architect_stamp_without_a_launch_record_is_denied`,
/// `a_launch_record_binds_one_process`, `an_architect_subagent_is_denied`,
/// `an_unestablished_identity_is_denied`,
/// `the_reason_verdict_equals_the_bool_verdict`.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "#8878 PR-I: the bool API; the hook's callers need the reason"
    )
)]
pub(crate) fn is_architect_main_thread(
    payload: &Value,
    env: &HookEnv,
    config: impl FnOnce() -> MpmConfig,
) -> bool {
    architect_main_thread(payload, env, config).is_ok()
}

/// The writes a tool call makes; `None` when it makes none.
fn call_writes(
    tool_name: &str,
    tool_input: Option<&Value>,
) -> Option<Result<Vec<AnchorWrite>, UnplaceableWrite>> {
    if EDIT_TOOLS.contains(&tool_name) {
        let path = edit_tool_target_path(tool_input)?;
        return Some(Ok(vec![AnchorWrite::Literal(path.to_string())]));
    }
    if tool_name != "Bash" {
        return None;
    }
    let command = tool_input?.get("command")?.as_str()?;
    match body_reading::as_read(anchor_writes(command)) {
        Ok(writes) if writes.iter().all(AnchorWrite::moves_only) => None,
        other => Some(other),
    }
}

/// The verdict once the call is known to write and not to be the Architect.
///
/// What: an unknown home ([`unknown_home_reason`]), an unplaceable write, or
/// a config location that does not resolve deny outright; otherwise the first
/// write [`judge_writes`] denies in any directory the command spells. #13033: `plain_only` is [`Anchors::plain_only`].
/// Test: `an_unknown_home_denies_every_write`, `an_unplaceable_write_is_denied`,
/// `an_unlocatable_anchor_denies_every_write`.
fn decide(
    writes: Result<Vec<AnchorWrite>, UnplaceableWrite>,
    cwd: Option<&Path>,
    home: Option<&Path>,
    command: Option<&str>,
    plain_only: bool,
) -> Option<String> {
    // #8878 Q4 (i): no home, no anchor location — every write is refused.
    let Some(home) = home else {
        return Some(unknown_home_reason());
    };
    let writes = match writes {
        Ok(writes) => writes,
        Err(what) => return Some(unplaceable_reason(what)),
    };
    let mut anchors = match Anchors::locate(home) {
        Ok(anchors) => anchors,
        Err(path) => return Some(unlocatable_anchor_reason(&path, home)),
    };
    // #12322: the deny text quotes the command as written.
    anchors.command = command.map(str::to_owned);
    anchors.plain_only = plain_only;
    // #12419 fix round: a spelled working directory that is an anchor directory.
    let dirs = WorkDirs::of(&writes, cwd, home);
    anchors.anchored_work_dir = anchors.work_dir_is_anchor(&dirs, home);
    judge_writes(&anchors, &writes, &dirs, home)
}

/// Every normal path component of `paths`: the names an unplaceable
/// target's file name is compared against.
fn component_names(paths: &[PathBuf]) -> Vec<String> {
    paths
        .iter()
        .flat_map(|path| path.components())
        .filter_map(|c| match c {
            Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect()
}

/// Where the anchors are, resolved once per evaluation.
struct Anchors {
    /// Resolved paths that are protected together with every directory above
    /// them: the config, and the arming directory whenever it resolves — so
    /// `twin/` and `twin/armed/` are protected even with no record live.
    guarded: Vec<PathBuf>,
    /// The identities of the config and the #8454 anchors that exist.
    ids: Vec<FileId>,
    /// The live arming records of each root, when its directory holds a
    /// `*.json` (or cannot be read).
    armed: Vec<ArmedAnchors>,
    /// Trees every path under which is refused: the Architect launch
    /// directory, and the `twin/` tree when the arming directory does not
    /// resolve.
    fence: Vec<PathBuf>,
    /// Whether a `*.json` name could be an arming record: records are live,
    /// or the arming directory cannot be seen.
    records_live: bool,
    /// Every path component of every anchor, lexical and resolved: the names
    /// an unplaceable target's file name is compared against.
    names: Vec<String>,
    /// #9815 (ruling (b)): when set, [`Self::could_be`] compares only these
    /// question-table names, by [`names::could_name_table`].
    table_names: Option<Vec<String>>,
    /// #12322: the raw Bash command, so a deny can show a `$(…)` body the
    /// segment splitter emptied. Display only; no verdict reads it.
    command: Option<String>,
    /// #12419 fix round: the hook cwd or a spelled `cd`/`pushd` target is an
    /// anchor directory ([`Self::work_dir_is_anchor`]), so a bare variable or
    /// glob written there is refused ([`Self::lands_in_anchor_dir`]).
    anchored_work_dir: Option<work_dir::AnchoredDir>,
    /// #13033: set for the Architect's main thread, whose write needs a grant,
    /// and for every session while a channel taint is live (#8433): a `${…}`
    /// form other than `${NAME}` is read as any text.
    plain_only: bool,
}

/// The live arming records.
pub(super) struct ArmedAnchors {
    /// The resolved `~/.trusty-mpm/twin/armed`.
    dir: PathBuf,
    /// Each record's identity.
    ids: Vec<FileId>,
}

impl Anchors {
    /// An empty anchor set a child module fills: the taint (#8433) and
    /// question-table (#9815) seals judge their own paths alone.
    fn bare(records_live: bool) -> Self {
        Self {
            guarded: Vec::new(),
            ids: Vec::new(),
            armed: Vec::new(),
            fence: Vec::new(),
            records_live,
            names: Vec::new(),
            table_names: None,
            command: None,
            anchored_work_dir: None,
            plain_only: false,
        }
    }

    /// Resolve the anchors under `home`; `Err(path)` when the config's own
    /// location does not resolve.
    ///
    /// What: an arming directory that does not resolve (`twin` written as a
    /// file, a link loop) no longer refuses every write; it fences the `twin/`
    /// tree, lexical and resolved, and counts records as live. The Architect
    /// launch directory is always fenced.
    /// #11821 P3: every `.trusty-mpm` root [`roots::anchor_roots`] names.
    /// Test: `an_unlocatable_anchor_denies_every_write`,
    /// `a_blocked_arming_dir_fences_only_the_twin_tree`,
    /// `the_launch_record_dir_is_an_anchor`,
    /// `a_configured_config_dir_anchor_write_is_denied`.
    fn locate(home: &Path) -> Result<Self, PathBuf> {
        // #11821 P3: `$HOME`'s root and the configured config dir's root.
        let mut parts = Vec::new();
        for root in roots::anchor_roots(home)? {
            parts.push(roots::RootAnchors::locate(&root)?);
        }
        // #8454: `config.yaml` and the managed settings, same rules.
        let extra = egress::EgressAnchors::locate(home)?;
        let (mut guarded, mut paths, mut ids) = (extra.guarded, extra.paths, extra.ids);
        // #12077 part 4c: the carrier body directory is fenced (egress module).
        let (mut armed, mut fence, mut records_live) = (Vec::new(), extra.fence, false);
        for part in parts {
            guarded.extend(part.guarded);
            paths.extend(part.paths);
            ids.extend(part.ids);
            armed.extend(part.armed);
            fence.extend(part.fence);
            records_live |= part.records_live;
        }
        // #8433: the channel taint directory is sealed the same way, and while
        // a taint is live a `*.json` in an unknown directory could be one.
        let taint = taint::TaintAnchor::locate(home);
        taint.extend(&mut guarded, &mut fence, &mut paths);
        // #9815: the question table's files, with the config's rules.
        let questions = questions::QuestionsAnchor::locate(home)?;
        guarded.extend(questions.guarded);
        paths.extend(questions.paths);
        let mut names = component_names(&paths);
        // #8939: the `tm env` grant directory under the launch-record anchor.
        names.push(GRANT_DIR.to_owned());
        Ok(Self {
            guarded,
            ids: ids.into_iter().chain(questions.ids).collect(),
            records_live: records_live || taint.live,
            armed,
            fence,
            names,
            table_names: None,
            command: None,
            anchored_work_dir: None,
            plain_only: false,
        })
    }

    /// Whether a resolved path is an anchor, a directory above one, a hard
    /// link to one, or inside the fenced `twin/` tree.
    fn is_anchor(&self, resolved: &Path) -> bool {
        if self.guarded.iter().any(|p| starts_with_ci(p, resolved)) {
            return true;
        }
        if self.fence.iter().any(|f| starts_with_ci(resolved, f)) {
            return true;
        }
        let id = file_id(resolved);
        if id.is_some_and(|id| self.ids.contains(&id)) {
            return true;
        }
        self.armed.iter().any(|armed| {
            id.is_some_and(|id| armed.ids.contains(&id))
                || (resolved.parent().is_some_and(|p| same_ci(p, &armed.dir))
                    && resolved.file_name().is_some_and(is_json))
        })
    }

    /// The deny for one write, or `None` when it misses every anchor.
    fn judge(&self, write: &AnchorWrite, base: Option<&Path>, home: &Path) -> Option<String> {
        match write {
            // #12419: a glob or expansion is judged by its literal directory.
            AnchorWrite::File(spelling) => self.judge_word(&dequote(spelling), base, home),
            AnchorWrite::Literal(path) => self.judge_placed(path, place(path, base, home, false)),
            AnchorWrite::Source(word) => self.judge_word(word, base, home),
            AnchorWrite::Into {
                dest,
                names,
                dest_too,
                .. // #13016: `parents` is unused here; names arrive pre-read
            } => self.judge_into(dest, names, *dest_too, base, home),
            AnchorWrite::IntoUnnamed(dir) => self.judge_unnamed(dir, base, home),
            AnchorWrite::Delete(word) => self.judge_delete(word, base, home),
            AnchorWrite::DirChange(_)
            | AnchorWrite::ProgramDir { .. }
            | AnchorWrite::Unseen => None,
        }
    }

    /// [`Self::judge`] for a placed single path.
    fn judge_placed(&self, spelling: &str, placed: Placed) -> Option<String> {
        match placed {
            Placed::At(path) => match resolve(&path) {
                Resolved::Path(resolved) => {
                    self.is_anchor(&resolved).then(|| anchor_reason(spelling))
                }
                // #8878 Q4 (ii): an unresolvable target could be an anchor.
                Resolved::Unresolvable => self.unresolvable(&path, spelling),
            },
            Placed::Unknown => self
                .could_be(spelling)
                .then(|| self.unknown_reason(spelling)),
        }
    }

    /// [`Self::judge`] for a copy verb: the destination, or each entry it
    /// receives when it is a directory.
    fn judge_into(
        &self,
        dest: &str,
        names: &[String],
        dest_too: bool,
        base: Option<&Path>,
        home: &Path,
    ) -> Option<String> {
        let entry = |name: &str| format!("{}/{name}", dest.trim_end_matches('/'));
        let path = match place(dest, base, home, true) {
            Placed::At(path) => path,
            // #12419: a pattern destination, and each entry under it.
            Placed::Unknown if self.reads_patterns() && has_shell_pattern(dest) => {
                return self.judge_pattern_into(dest, names, base, home);
            }
            Placed::Unknown => {
                if self.could_be_dest(dest, dest_too) {
                    return Some(self.unknown_reason(dest));
                }
                let name = names.iter().find(|name| self.could_be_unplaced(name))?;
                return Some(self.unknown_reason(&entry(name)));
            }
        };
        let resolved = match resolve(&path) {
            Resolved::Path(resolved) => resolved,
            Resolved::Unresolvable => return self.unresolvable(&path, dest),
        };
        // #13887: a disk read, off the text clock.
        let is_dir = outside(|| resolved.is_dir());
        if !is_dir || dest_too {
            if self.is_anchor(&resolved) && !body_home(&resolved, home) {
                return Some(anchor_reason(dest));
            }
            if !is_dir {
                return None;
            }
        }
        names.iter().find_map(|name| {
            // #12419: a pattern entry is judged as `dest/name`, never the bare
            // name, so `cp $f ~/.trusty-mpm/` stays refused.
            if self.reads_patterns() && has_shell_pattern(name) && !name.starts_with('~') {
                return self.judge_word(&entry(name), base, home);
            }
            if has_shell_pattern(name) || name.starts_with('~') {
                return self
                    .could_be(name)
                    .then(|| self.unknown_reason(&entry(name)));
            }
            // #14108: `cp -r x/. ~` writes no file it names.
            let path = resolved.join(name);
            (!body_home(&path, home))
                .then(|| self.judge_placed(&entry(name), Placed::At(path)))
                .flatten()
        })
    }

    /// [`Self::judge`] for a directory receiving entries the command does not
    /// name (`xargs cp -t DIR`, #8878 finding 4).
    ///
    /// What: denies a directory that cannot be placed or resolved, that is an
    /// anchor or above one, or that already holds an entry leading to an
    /// anchor (the copy would write through it). A missing directory receives
    /// nothing; one that cannot be listed denies.
    /// Test: `a_q2_verb_through_xargs_is_denied`.
    fn judge_unnamed(&self, dir: &str, base: Option<&Path>, home: &Path) -> Option<String> {
        let Placed::At(path) = place(dir, base, home, true) else {
            return (!body_reading::reads_bodies()).then(|| self.unknown_reason(dir));
        };
        let Resolved::Path(resolved) = resolve(&path) else {
            return self.unresolvable(&path, dir);
        };
        if body_home(&resolved, home) {
            return None;
        }
        if self.is_anchor(&resolved) {
            return Some(anchor_reason(dir));
        }
        // #13887: the listing is a disk read, off the text clock.
        let listed = outside(|| -> std::io::Result<Vec<PathBuf>> {
            std::fs::read_dir(&resolved)?
                .map(|entry| entry.map(|e| e.path()))
                .collect()
        });
        let entries = match listed {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => return self.unresolvable(&resolved, dir),
            Ok(entries) => entries,
        };
        for entry in entries {
            let spelling = entry.display().to_string();
            let reason = self.judge_placed(&spelling, Placed::At(entry));
            if reason.is_some() {
                return reason;
            }
        }
        None
    }
}

/// The live arming records in `dir`, or `None` when it holds no `*.json`.
///
/// What: a missing directory is not live. A directory that cannot be read, or
/// an entry that cannot be listed, is live — fail closed.
/// Test: `a_live_armed_record_is_an_anchor`, `an_unreadable_armed_dir_is_live`.
pub(super) fn live_armed(dir: PathBuf) -> Option<ArmedAnchors> {
    // #13887: a disk read, off the text clock.
    outside(|| live_armed_on_disk(dir))
}

/// [`live_armed`], reading the disk.
fn live_armed_on_disk(dir: PathBuf) -> Option<ArmedAnchors> {
    let entries = match std::fs::read_dir(&dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => {
            return Some(ArmedAnchors {
                dir,
                ids: Vec::new(),
            });
        }
        Ok(entries) => entries,
    };
    let (mut live, mut ids) = (false, Vec::new());
    for entry in entries {
        let Ok(entry) = entry else {
            live = true;
            continue;
        };
        if is_json(&entry.file_name()) {
            live = true;
            ids.extend(file_id(&entry.path()));
        }
    }
    live.then_some(ArmedAnchors { dir, ids })
}

/// The closing sentence every deny carries.
// #11821: concat! so the path-naming pieces can carry their waiver; bytes unchanged.
const REMEDY: &str = concat!(
    "Trust anchors are `~/.trusty-mpm/config.toml`, ", // path-literal: allow (display text)
    "`~/.trusty-mpm/architect-launch/`, `~/.trusty-tools/trusty-mpm/config.yaml` and the managed ", // path-literal: allow (display text)
    "`claude-config/settings.json` and `settings.local.json` (#8454), `~/.ssh/authorized_keys` ",
    "and `~/.trusty-tools/trusty-common/config.yaml` (#11463), and, while any exist, ", // path-literal: allow (display text)
    "`~/.trusty-mpm/twin/armed/*.json`. `~/.trusty-tools/install.toml` is an anchor, and with a ", // path-literal: allow (display text)
    "configured config dir (`TRUSTY_MPM_CONFIG_DIR`, `install.toml` `config_dir`) the same \
     `.trusty-mpm` and `.trusty-tools` files under it are anchors too (#11821). Only the \
     Architect session's main thread may write them — no PM, agent or subagent — and \
     `TRUSTY_MPM_PM_UNRESTRICTED` / `TRUSTY_MPM_DISABLE_HOOKS` do not lift this rule. Ask the operator, or make the change from the Architect session. ",
    "`~/.trusty-tools/trusty-mpm/channels/taint/` is an anchor no session may write (#8433), ", // path-literal: allow (display text)
    "as are `channels/questions.jsonl` and its `.lock` and `.torn` files (#9815), and \
     `channels/inbound_claims.jsonl` and its `.lock`, `.torn` and `.prune` files (#9923).",
);

/// The deny for a write, link or rename that resolves to an anchor.
fn anchor_reason(target: &str) -> String {
    format!(
        "Trust-anchor write denied (#8878): `{target}` resolves to a trust anchor, a directory \
         holding one, or a link to one. {REMEDY}"
    )
}

/// The deny for a write whose target does not resolve (Q4 ii).
fn unresolvable_reason(target: &str) -> String {
    format!(
        "Trust-anchor write denied (#8878): `{target}` does not resolve (a symlink loop, an \
         unreadable directory, or a path through a file), so the guard cannot rule out that it \
         lands on a trust anchor. {REMEDY}"
    )
}

/// The deny when the home directory is unknown (Q4 i).
fn unknown_home_reason() -> String {
    format!(
        "Trust-anchor write denied (#8878): the home directory is unknown, so the guard cannot \
         locate the trust anchors and refuses every write. {REMEDY}"
    )
}

/// The deny when an anchor's own location does not resolve.
///
/// #11821: when that location is `install.toml` itself, the deny says how to
/// recover, since no hooked session may write the file.
/// Test: `a_broken_install_file_denies_every_write`.
fn unlocatable_anchor_reason(path: &Path, home: &Path) -> String {
    if path == trusty_common::install_paths::install_file_path(home) {
        return format!(
            "Trust-anchor write denied (#8878, #11821): `{0}` is broken or unreadable, so the \
             guard cannot locate the trust anchors and refuses every write. Fix or remove `{0}` \
             from your own shell, outside any hooked session: a hooked session cannot write it. \
             {REMEDY}",
            path.display()
        );
    }
    format!(
        "Trust-anchor write denied (#8878): `{}` does not resolve, so the guard cannot locate the \
         trust anchors and refuses every write. {REMEDY}",
        path.display()
    )
}

/// The deny for a write the guard cannot place at all.
fn unplaceable_reason(what: UnplaceableWrite) -> String {
    format!(
        "Trust-anchor write denied (#8878): this command writes through {what}, so the guard \
         cannot tell whether the write lands on a trust anchor. {REMEDY}"
    )
}

// #8454 S2: the egress-guard anchors, delete verbs and project-settings rule.
#[path = "pm_guard_trust_anchor_egress.rs"]
mod egress;

// #8433 P0: the channel taint directory as a trust anchor.
#[path = "pm_guard_trust_anchor_taint.rs"]
mod taint;

// #9815 (P2a of #8433): the channel question table as a trust anchor.
#[path = "pm_guard_trust_anchor_questions.rs"]
mod questions;

// #11821 P3: the `.trusty-mpm` roots, `$HOME`'s and the configured one.
#[path = "pm_guard_trust_anchor_roots.rs"]
mod roots;

// #8878, #9815: the name rules for a target the guard cannot place.
#[path = "pm_guard_trust_anchor_names.rs"]
mod names;

// #12419: a glob or expansion target is judged by its literal directory.
#[path = "pm_guard_trust_anchor_pattern.rs"]
mod pattern;
use pattern::body_home;

// #12419: the directories a relative write can land in.
#[path = "pm_guard_trust_anchor_work_dir.rs"]
mod work_dir;
use work_dir::{WorkDirs, judge_writes};

// #12322: the deny text for an unplaceable target names the token it skipped.
#[path = "pm_guard_trust_anchor_unknown.rs"]
mod unknown;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_egress_tests.rs"]
mod egress_tests;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_heredoc_tests.rs"]
mod heredoc_tests;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_remote_gate_tests.rs"]
mod remote_gate_tests;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_pattern_tests.rs"]
mod pattern_tests;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_lift_tests.rs"]
mod lift_tests;

#[cfg(test)]
#[path = "pm_guard_assigned_dest_tests.rs"]
mod assigned_dest_tests;

#[cfg(test)]
#[path = "pm_guard_assigned_append_tests.rs"]
mod assigned_append_tests;

#[cfg(test)]
#[path = "pm_guard_trust_anchor_work_dir_tests.rs"]
mod work_dir_tests;

// #13972: a relative write after code the guard does not read.
#[cfg(test)]
#[path = "pm_guard_trust_anchor_unseen_dir_tests.rs"]
mod unseen_dir_tests;

#[cfg(test)]
#[path = "pm_guard_differential_13020_tests.rs"]
mod differential_13020_tests;

// #13068: a `~` destination after a `HOME` binding is refused.
#[cfg(test)]
#[path = "pm_guard_home_rebind_13068_tests.rs"]
mod home_rebind_13068_tests;

// #13068: the differential gate; a `HOME` binding only tightens `~` writes.
#[cfg(test)]
#[path = "pm_guard_differential_13068_tests.rs"]
mod differential_13068_tests;

// #14108: a body with no separator before it is judged as its commands.
#[cfg(test)]
#[path = "pm_guard_trust_anchor_brace_body_tests.rs"]
mod brace_body_tests;
