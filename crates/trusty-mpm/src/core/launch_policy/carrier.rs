//! The per-session `--settings` carrier for the owner policy (#8988 PR 1b).
//!
//! Why: Claude Code loads every user-scope MCP server and every claude.ai
//! connector into every session. A per-session settings file passed as
//! `--settings <file>` is the one carrier that subtracts them without writing
//! into a repository or into the operator's own settings (Architect df-D0d).
//! What: [`provision_settings_at`] resolves the owner layer
//! ([`super::resolve_and_record`]), turns its policy into a deny set
//! ([`deny_set`]: allow applied, then deny, the floor never named), and writes
//! `{"deniedMcpServers":[…],"disableClaudeAiConnectors":true}` plus, for a PM
//! launch (#8992), `"skillOverrides":{"<skill>":"off"}` and
//! `"permissions":{"deny":[…]}` ([`SettingsParts`]; each key only when it has
//! something to say; an Architect launch gets the MCP keys only, Q-B) to
//! `<state_root>/session-settings/<sha256 of the body>.json`, mode `0600`. The
//! name is the body's hash, so a file once written is never rewritten with other
//! contents: two launches in one cwd that read different `.claude.json` files
//! get two files, and identical policies share one. The directory is bounded by
//! the number of distinct policies; nothing deletes a file, because another
//! live session may have it as its `--settings`. No owner
//! layer, or a policy that subtracts nothing, writes nothing and adds no argv —
//! the launch is byte-identical to one before #8988.
//! Server names compare EXACTLY, case-sensitively, everywhere — the floor
//! check, the allow subtraction and the emitted names — because that is how
//! Claude Code matches `serverName`, so a differently-cased entry can neither
//! deny a floor server nor be dropped as one.
//! Fail-open: a bad owner file uses the last good policy; an unreadable
//! `.claude.json` keeps the explicit denies and every skill and tool part
//! (none reads the user scope); an unwritable settings file
//! launches with NO `--settings` and a notice that says the policy was not
//! applied. Every arm prints its notice; none refuses the launch — except an
//! unresolved repos root: a broken `install.toml` refuses it ([`ProvisionError`],
//! #11821 df-D1w), and an owner git could not tell refuses it when
//! an owner file exists or cannot be ruled out (#14431).
//! #12127: the same file carries the four launch keys `prepare_session`
//! recorded for the cwd (`outputStyle`, `model`, `autoMemoryEnabled`,
//! `skillOverrides`), so a launch with recorded keys always gets a file; a
//! record that cannot be read, or a file carrying those keys that cannot be
//! written, refuses the launch.
//! Test: `carrier_tests.rs`, `tests/owner_launch_config_8988.rs`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::compose::OwnerPolicy;
use super::floor::is_floor;
use super::{Outcome, OwnerInputs, OwnerResolution, resolve_and_record};
use crate::core::session_profile::SessionProfile;
use crate::core::skill_overrides::{OFF, SKILL_OVERRIDES_KEY};

/// Directory under the state root holding every per-session settings file.
pub const SESSION_SETTINGS_DIR: &str = "session-settings";

/// The Claude Code flag that loads an extra settings file.
pub const SETTINGS_FLAG: &str = "--settings";

/// What the owner layer adds to one launch.
///
/// Test: `a_written_policy_is_one_settings_argv_pair`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSettings {
    /// The settings file written for this launch; `None` adds nothing.
    pub file: Option<PathBuf>,
    /// The warning this launch printed, if any.
    pub notice: Option<String>,
}

impl LaunchSettings {
    /// [`settings_argv`] for this launch's file.
    pub fn argv(&self) -> Vec<String> {
        settings_argv(self.file.as_deref())
    }

    /// [`Self::argv`] for a line a shell re-splits: each token single-quoted,
    /// each with a leading space.
    ///
    /// Test: `shell_words_quote_the_path`.
    pub fn shell_words(&self) -> String {
        self.argv()
            .iter()
            .map(|a| {
                format!(
                    " {}",
                    crate::core::spawn_disclaim::pane::shell_single_quote(a)
                )
            })
            .collect()
    }
}

/// `["--settings", "<file>"]`, unquoted (exec and launch-spec argv), or empty.
///
/// Test: `a_written_policy_is_one_settings_argv_pair`.
pub fn settings_argv(file: Option<&Path>) -> Vec<String> {
    file.iter()
        .flat_map(|f| [SETTINGS_FLAG.to_owned(), f.display().to_string()])
        .collect()
}

/// The two composed files a relocated CLI launch names.
///
/// Why: `tm launch`, `tm connect` and the Architect pass one value through
/// `launch.rs`, which sits at the SLOC cap.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchFiles {
    /// The session-MCP file (`--mcp-config`).
    pub mcp_config: Option<PathBuf>,
    /// The owner settings file (`--settings`).
    pub settings: Option<PathBuf>,
    /// #12077: the opted-in sandbox payload, merged into the one inline
    /// `--settings`; `None` (the default) adds nothing.
    pub sandbox: Option<Value>,
}

/// What [`provision_settings_at`] reads from and writes to.
#[derive(Debug, Clone)]
pub struct CarrierInputs<'a> {
    /// The session's working directory.
    pub cwd: &'a Path,
    /// The managed repos root.
    pub repos_root: &'a Path,
    /// tm's state root (`~/.trusty-tools/trusty-mpm`).
    pub state_root: &'a Path,
    /// The directory whose `.claude.json` this launch's `claude` reads; `None`
    /// when it cannot be located.
    pub claude_json_dir: Option<&'a Path>,
    /// The profile this launch runs (#8992): an Architect gets the `[mcp]`
    /// part only.
    pub profile: SessionProfile,
    /// #12077 part 4c: tm's hooks for this launch; `None` adds none. Every
    /// production launch names them ([`provision_settings_with_exe`]).
    pub hooks: Option<super::carrier_hooks::LaunchHooks<'a>>,
}

/// The subtractive parts one launch's settings file can carry (#8992).
///
/// Why: the MCP deny depends on the user scope; the skill and tool parts do
/// not, so a failed `.claude.json` read must not drop them.
/// What: `mcp_deny` → `deniedMcpServers`, `connectors_off` →
/// `disableClaudeAiConnectors: true`, `skills_off` → `skillOverrides` (each
/// `"off"`), `tools_deny` → `permissions.deny`.
/// Test: `the_settings_body_carries_only_subtractive_keys`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsParts {
    /// Servers to deny.
    pub mcp_deny: BTreeSet<String>,
    /// Turn the claude.ai connectors off.
    pub connectors_off: bool,
    /// Skills to turn off.
    pub skills_off: BTreeSet<String>,
    /// Tools to deny.
    pub tools_deny: BTreeSet<String>,
}

impl SettingsParts {
    /// The parts `policy` gives a launch of `profile`, with the MCP deny set
    /// composed against `user_scope` ([`deny_set`]).
    ///
    /// Why: Architect ruling Q-B — the Architect keeps every tool and skill, as
    /// [`crate::core::pm_tool_trim`] leaves it every tool.
    /// Test: `an_architect_launch_gets_the_mcp_part_only`.
    pub fn for_launch(
        policy: &OwnerPolicy,
        user_scope: Option<&[String]>,
        profile: SessionProfile,
    ) -> Self {
        let mut parts = Self {
            mcp_deny: deny_set(policy, user_scope),
            connectors_off: policy.claude_ai_connectors == Some(false),
            ..Self::default()
        };
        // #8992 Q-B: the skill and tool parts are for a PM launch only.
        if !profile.is_architect() {
            parts.skills_off.clone_from(&policy.skills_off);
            parts.tools_deny.clone_from(&policy.tools_deny);
        }
        parts
    }
}

/// The servers to deny: `allow` applied to `user_scope`, then `deny`.
///
/// What: every `user_scope` name not in `allow` (when `allow` is set and the
/// user scope was readable), plus every `deny` name; never a floor name. All
/// comparisons are exact and case-sensitive (see the module doc).
/// Test: `allow_empty_denies_every_non_floor_server`,
/// `a_differently_cased_name_is_another_server`.
pub fn deny_set(policy: &OwnerPolicy, user_scope: Option<&[String]>) -> BTreeSet<String> {
    let mut deny: BTreeSet<String> = policy.deny.clone();
    if let (Some(allow), Some(user)) = (&policy.allow, user_scope) {
        deny.extend(user.iter().filter(|n| !allow.contains(*n)).cloned());
    }
    deny.retain(|name| !is_floor(name));
    deny
}

/// The settings JSON for `parts`, or `None` when it subtracts nothing.
///
/// What: `deniedMcpServers` (sorted `{"serverName": …}` entries),
/// `"disableClaudeAiConnectors": true`, `skillOverrides` (sorted, every value
/// `"off"`) and `permissions.deny` (sorted), each only when non-empty or set.
/// Never an allow-type key, never `"on"`, never `ask`, and never
/// `disableClaudeAiConnectors: false` (#7422 trust gate: tm only subtracts).
/// Test: `the_settings_body_carries_only_subtractive_keys`,
/// `the_settings_file_never_carries_an_allow_on_or_ask`.
pub fn settings_body(parts: &SettingsParts) -> Option<String> {
    let map = settings_map(parts);
    (!map.is_empty()).then(|| format!("{:#}", Value::Object(map)))
}

/// The object [`settings_body`] serialises; empty when it subtracts nothing.
fn settings_map(parts: &SettingsParts) -> serde_json::Map<String, Value> {
    let mut map = serde_json::Map::new();
    if !parts.mcp_deny.is_empty() {
        let entries = parts
            .mcp_deny
            .iter()
            .map(|n| json!({ "serverName": n }))
            .collect();
        map.insert("deniedMcpServers".to_owned(), Value::Array(entries));
    }
    if parts.connectors_off {
        map.insert("disableClaudeAiConnectors".to_owned(), Value::Bool(true));
    }
    // #8992 Q-A: an owner only turns skills off, so the one value is "off".
    if !parts.skills_off.is_empty() {
        let off = parts
            .skills_off
            .iter()
            .map(|n| (n.clone(), json!(OFF)))
            .collect();
        map.insert(SKILL_OVERRIDES_KEY.to_owned(), Value::Object(off));
    }
    if !parts.tools_deny.is_empty() {
        map.insert(
            "permissions".to_owned(),
            json!({ "deny": parts.tools_deny.iter().collect::<Vec<_>>() }),
        );
    }
    map
}

/// Where the settings file for `body` lives:
/// `<state_root>/session-settings/<sha256 hex of body>.json`.
///
/// Why: the deny set depends on the `.claude.json` a launch read as well as on
/// the cwd, so a cwd-keyed name let one launch overwrite another's file inside
/// its write-to-startup window (#8988).
/// What: content-addressed, so a path never holds two different bodies.
/// Test: `launches_in_one_cwd_with_different_claude_json_get_different_files`,
/// `identical_policies_in_one_cwd_share_one_file`.
pub fn settings_path_at(state_root: &Path, body: &str) -> PathBuf {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::digest(body.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    state_root
        .join(SESSION_SETTINGS_DIR)
        .join(format!("{hex}.json"))
}

/// Resolve the owner layer and write this launch's settings file.
///
/// Why: see the module doc. #12127: the file is also the one carrier of the
/// launch keys `prepare_session` recorded for `cwd`
/// ([`crate::core::session_launch::read_launch_keys`]), merged into the owner
/// body, because Claude Code keeps only the last `--settings`.
/// What: no effective policy and no recorded keys → no file. Otherwise the
/// user scope is read from `claude_json_dir/.claude.json`
/// ([`crate::core::session_mcp_scope::user_scope_servers`]), the deny set
/// composed, the launch keys merged in, and the body written atomically. Each
/// owner-policy failure arm is a notice, printed to stderr and logged.
///
/// # Errors
///
/// #12127: [`ProvisionError::LaunchKeys`] for an unreadable or malformed
/// record, [`ProvisionError::Write`] when a body carrying launch keys cannot
/// be written; both refuse the launch rather than run without the keys.
/// #14431: [`ProvisionError::OwnerUnresolved`] when the owner is not known and
/// a policy could be missed.
///
/// Test: every test in `carrier_tests.rs`;
/// `the_carrier_payload_carries_the_launch_keys_12127`,
/// `an_unresolvable_project_identity_refuses_the_carrier_when_a_project_record_exists_12077`,
/// `an_unresolvable_project_identity_warns_and_launches_with_no_project_record_12077`,
/// `a_malformed_record_refuses_the_carrier_12127`,
/// `an_unwritable_launch_key_body_refuses_the_carrier_12127`,
/// `a_launch_in_a_bare_repository_applies_the_owner_policy_14431`,
/// `a_launch_whose_owner_git_cannot_tell_is_refused_14431`,
/// `an_unknown_owner_launches_with_a_notice_when_no_owner_file_exists_14431`,
/// `an_unknown_owner_is_refused_when_the_repos_root_cannot_be_listed_14431`.
pub fn provision_settings_at(inputs: &CarrierInputs<'_>) -> Result<LaunchSettings, ProvisionError> {
    // #12127: before the owner lookup, so a bad record refuses with nothing recorded.
    let mut launch = crate::core::session_launch::read_launch_keys(inputs.cwd)?.unwrap_or_default();
    // #12077 row 13: plus the excludes `tm doctor --fix` kept for this project,
    // from whichever checkout it ran in. A git error refuses only when a
    // project record exists (Architect 13:24Z); otherwise it is a notice.
    use crate::core::session_launch::launch_keys::project_excludes_for_launch;
    let project = project_excludes_for_launch(inputs.cwd, inputs.state_root)?;
    if let Some(excludes) = &project.excludes {
        let slot = launch
            .entry(crate::core::claude_md_excludes::EXCLUDES_KEY.to_owned())
            .or_insert_with(|| Value::Array(Vec::new()));
        crate::core::claude_sandbox::merge_settings_payload(slot, excludes);
    }
    let resolution = resolve_and_record(&OwnerInputs {
        cwd: inputs.cwd,
        repos_root: inputs.repos_root,
        state_root: inputs.state_root,
    });
    // #14431: an unknown owner whose policy could be missed refuses before any write.
    if let Outcome::Unresolved {
        reason,
        at_risk: Some(at_risk),
    } = &resolution.outcome
    {
        return Err(ProvisionError::OwnerUnresolved {
            cwd: inputs.cwd.to_path_buf(),
            reason: reason.clone(),
            at_risk: at_risk.clone(),
        });
    }
    let mut notices: Vec<String> = resolution_notice(&resolution).into_iter().collect();
    notices.extend(project.warning);
    // #12077 part 4c: built at carrier time on every launch, never recorded.
    let hooks = super::carrier_hooks::hooks_for_launch(inputs)?;
    // #12077 (b): so is tm's `statusLine`; no project or user file carries it.
    if let Some(entry) = super::carrier_hooks::statusline_for_launch(inputs) {
        launch.insert(
            crate::core::claude_sandbox::STATUSLINE_KEY.to_owned(),
            entry,
        );
    }
    let settings = write_settings(inputs, resolution.effective(), &launch, hooks, &mut notices);
    let notice = (!notices.is_empty()).then(|| notices.join("; "));
    if let Some(text) = &notice {
        eprintln!("tm: warning: {text}");
        tracing::warn!(cwd = %inputs.cwd.display(), "owner launch policy: {text} (#8988)");
    }
    Ok(LaunchSettings {
        file: settings?,
        notice,
    })
}

/// Compose and write `policy` with the `launch` keys merged in; `None` when
/// there is nothing to write, or when an owner-only body could not be written
/// (with a notice saying the policy was NOT applied).
fn write_settings(
    inputs: &CarrierInputs<'_>,
    policy: Option<&OwnerPolicy>,
    launch: &serde_json::Map<String, Value>,
    hooks: Option<Value>,
    notices: &mut Vec<String>,
) -> Result<Option<PathBuf>, ProvisionError> {
    let mut map = match policy {
        Some(policy) => owner_map(inputs, policy, notices),
        None => serde_json::Map::new(),
    };
    let carries_hooks = hooks.is_some();
    if let Some(hooks) = hooks {
        // #12077: Q4 is pending with the owner; a `disableAllHooks: false`
        // hardening would be one `map.insert` on the line after this one.
        map.insert("hooks".to_owned(), hooks);
    }
    let mut body = Value::Object(map);
    // #12127: one payload; a `skillOverrides` map unions with the owner's.
    crate::core::claude_sandbox::merge_settings_payload(&mut body, &Value::Object(launch.clone()));
    if body.as_object().is_none_or(serde_json::Map::is_empty) {
        return Ok(None);
    }
    let body = format!("{body:#}");
    let path = settings_path_at(inputs.state_root, &body);
    match write_owner_only(&path, body.as_bytes()) {
        Ok(()) => Ok(Some(path)),
        // #12127: the launch keys must reach the launch; refuse, never run without them.
        // #12077 part 4c: so must the hooks (Q1), the Architect's guard included.
        Err(source) if !launch.is_empty() || carries_hooks => {
            Err(ProvisionError::Write { path, source })
        }
        // #8988 Fail-Open Check: launch without the flag, and say so.
        Err(err) => {
            // #8992: the notice names the whole launch policy, not only MCP.
            notices.push(format!(
                "owner launch policy NOT applied: could not write {}: {err}; this session \
                 runs without the owner's MCP, skill and tool subtractions",
                path.display()
            ));
            Ok(None)
        }
    }
}

/// The owner body for `policy`, composed against the user scope.
fn owner_map(
    inputs: &CarrierInputs<'_>,
    policy: &OwnerPolicy,
    notices: &mut Vec<String>,
) -> serde_json::Map<String, Value> {
    let user = match inputs.claude_json_dir {
        Some(dir) => crate::core::session_mcp_scope::user_scope_servers(dir),
        None => Err("no home directory to locate .claude.json".to_owned()),
    };
    let user = match user {
        Ok(names) => Some(names),
        Err(reason) if policy.allow.is_some() => {
            notices.push(format!(
                "{reason}; the owner `allow` list could not be applied, only its explicit denies"
            ));
            None
        }
        Err(_) => None,
    };
    // #8992: the skill and tool parts never depend on the user-scope read.
    settings_map(&SettingsParts::for_launch(
        policy,
        user.as_deref(),
        inputs.profile,
    ))
}

/// The notice an owner resolution owes the operator, if any.
fn resolution_notice(resolution: &OwnerResolution) -> Option<String> {
    let file = resolution
        .file
        .as_deref()
        .map(|f| f.display().to_string())
        .unwrap_or_default();
    match &resolution.outcome {
        Outcome::Fallback { error, last_good } => Some(format!(
            "owner config {file} INVALID ({error}); using last good policy from {}",
            last_good.recorded_at
        )),
        Outcome::Skipped {
            error,
            last_good_error,
        } => Some(format!(
            "owner config {file} INVALID ({error}); no last good policy{}, owner layer skipped",
            last_good_error
                .as_deref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default()
        )),
        Outcome::NoFile {
            retire_error: Some(err),
            ..
        } => Some(format!(
            "owner config {file} is gone but its last good record could not be retired \
             ({err}); the owner layer is off for this launch, but a later bad file would \
             fall back to that stale record"
        )),
        // #14431: only the harmless case arrives here; the other one refuses.
        Outcome::Unresolved { reason, .. } => Some(format!(
            "cannot tell which owner this folder belongs to, because {reason}; no owner \
             config exists, so no owner policy is missed"
        )),
        Outcome::NoOwner | Outcome::NoFile { .. } | Outcome::Loaded(_) => None,
    }
}

/// Write `bytes` to `path` atomically, owner-only (`0600` file, `0700` dir).
fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    crate::core::home_write_fence::check(path); // #8545
    let dir = path.parent().unwrap_or(path);
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let tmp = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let result = options
        .open(&tmp)
        .and_then(|mut f| std::io::Write::write_all(&mut f, bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Why a launch refuses to provision its owner policy (#11821 df-D1w).
///
/// Why: with the repos root unresolved, the owner lookup reads the default
/// root, finds no owner file, and retires the owner's last-good record — the
/// launch then runs with no policy and no notice.
/// Test: `owner_launch_policy_refuses_and_keeps_last_good_on_a_broken_install_file`.
/// #12127: also an unreadable launch-settings record, or a body carrying the
/// launch keys that could not be written.
#[derive(Debug, thiserror::Error)]
pub enum ProvisionError {
    /// The repos root is unresolved (#11821 df-D1w).
    #[error(
        "owner launch policy refused: the managed repos root is unresolved because \
         install.toml is broken ({0}); fix ~/.trusty-tools/install.toml or set TRUSTY_MPM_REPOS_ROOT" // path-literal: allow
    )]
    ReposRoot(#[from] trusty_common::install_paths::InstallPathsError),
    /// #14431: git could not read the repository, so its owner is not known.
    #[error(
        "owner launch policy refused: tm cannot tell which owner {cwd} belongs to, because \
         {reason}; a policy could be missed: {at_risk}. Refusing the launch rather than run it \
         without the owner's policy; repair the repository or start in its checkout"
    )]
    OwnerUnresolved {
        /// The session's working directory.
        cwd: PathBuf,
        /// Why git gave no answer.
        reason: String,
        /// Why a policy could be missed.
        at_risk: String,
    },
    /// #12127: the launch-settings record could not be read.
    #[error(transparent)]
    LaunchKeys(#[from] crate::core::session_launch::LaunchKeysError),
    /// #12127: the settings file carrying the launch keys (#12077: or tm's
    /// hooks) could not be written.
    #[error(
        "#12127 launch settings NOT applied: could not write {path}: {source}; refusing the launch"
    )]
    Write {
        /// The settings file.
        path: PathBuf,
        /// The write error.
        source: std::io::Error,
    },
    /// #12077 part 4c (Q2): no stable hook binary resolves, so the launch
    /// would run without its guard.
    #[error("#12077 refusing the launch: tm's hooks cannot be built: {0}")]
    HookExe(#[from] crate::core::standalone::hooks::StableHookExeError),
    /// #12077 part 4c: tm's old hooks could not be removed from a project file.
    #[error(transparent)]
    Strip(#[from] crate::core::session_launch::launch_hooks::StripError),
    /// #12077 part 4c: an Architect's Claude Code is below the hook floor (#10459).
    #[error(transparent)]
    ArchitectVersion(#[from] crate::core::architect_claude_version::ArchitectVersionError),
    /// #12077 part 4c: no home resolves, so no body could carry tm's hooks.
    #[error("#12077 refusing the launch: no tm state root resolves (no home directory)")]
    StateRoot,
}

/// [`provision_settings_at`] for a production launch under `state_root`.
///
/// Why: every launch path makes the same call; only the state root and the
/// relocated config dir differ.
/// What: the repos root from [`crate::core::repo_paths::try_repos_root`]; a
/// broken `install.toml` is a [`ProvisionError`] that refuses the launch and
/// touches no last-good record (#11821 df-D1w). The `.claude.json` directory is
/// `config_dir` for a relocated launch, else the one an unrelocated `claude`
/// reads: `$CLAUDE_CONFIG_DIR` when set, else the home directory
/// (`~/.claude.json`). `profile` is the launch's resolved profile (#8992).
/// Test: `an_unrelocated_launch_reads_the_operators_claude_json`,
/// `owner_launch_policy_refuses_and_keeps_last_good_on_a_broken_install_file`.
pub fn provision_settings(
    state_root: &Path,
    cwd: &Path,
    config_dir: Option<&Path>,
    profile: SessionProfile,
) -> Result<LaunchSettings, ProvisionError> {
    provision_settings_with_exe(state_root, cwd, config_dir, profile, None)
}

/// [`provision_settings`] with the hook binary pinned by the caller.
///
/// Why (#12077 part 4c): the control plane's `hook_exe` and the managed
/// runtime's test seam pin the binary; production passes `None`.
/// What: resolves [`super::carrier_hooks::resolve_launch_hooks`] (a refusal
/// refuses the launch, Q2) and provisions with those hooks.
/// Test: `an_unresolvable_hook_binary_refuses_a_pm_launch_12077`.
pub fn provision_settings_with_exe(
    state_root: &Path,
    cwd: &Path,
    config_dir: Option<&Path>,
    profile: SessionProfile,
    exe_override: Option<&Path>,
) -> Result<LaunchSettings, ProvisionError> {
    let resolved = super::carrier_hooks::resolve_launch_hooks(cwd, exe_override);
    provision_settings_resolved(state_root, cwd, config_dir, profile, resolved)
}

/// [`provision_settings_with_exe`] with the hook resolution supplied.
///
/// Why: `resolve_stable_hook_exe`'s PATH fallback rescues a refused binary on
/// any host with `tm` installed, so the Q2 refusal arm needs a seam.
/// What: a resolution error refuses the launch before anything is written.
/// Test: `an_unresolvable_hook_binary_refuses_a_pm_launch_12077`.
pub(crate) fn provision_settings_resolved(
    state_root: &Path,
    cwd: &Path,
    config_dir: Option<&Path>,
    profile: SessionProfile,
    resolved: Result<(crate::core::paths::FrameworkPaths, PathBuf), ProvisionError>,
) -> Result<LaunchSettings, ProvisionError> {
    // #11821: df-D1w — an unresolved root refuses before the owner lookup, so
    // the defaulted root can never retire the owner's last-good record.
    let repos_root = crate::core::repo_paths::try_repos_root()?;
    // #12077 part 4c (Q2): a tm session never runs unguarded.
    let (fw, exe) = resolved?;
    let claude_json_dir = claude_json_dir(config_dir);
    provision_settings_at(&CarrierInputs {
        cwd,
        repos_root: &repos_root,
        state_root,
        claude_json_dir: claude_json_dir.as_deref(),
        profile,
        hooks: Some(super::carrier_hooks::LaunchHooks { fw: &fw, exe: &exe }),
    })
}

/// [`provision_settings`] under the process home's state root.
///
/// #12077 part 4c: no resolvable home refuses the launch
/// ([`ProvisionError::StateRoot`]); it used to add nothing, which now means
/// a launch with no hooks.
/// Test: `no_state_root_refuses_the_launch_12077`.
pub fn provision_settings_default(
    cwd: &Path,
    config_dir: Option<&Path>,
    profile: SessionProfile,
) -> Result<LaunchSettings, ProvisionError> {
    provision_settings_default_in(super::state_root(), cwd, config_dir, profile)
}

/// [`provision_settings_default`] with the state root supplied.
fn provision_settings_default_in(
    state_root: Option<PathBuf>,
    cwd: &Path,
    config_dir: Option<&Path>,
    profile: SessionProfile,
) -> Result<LaunchSettings, ProvisionError> {
    // #11821: the refusal propagates. #12077 part 4c: so does a missing home.
    let root = state_root.ok_or(ProvisionError::StateRoot)?;
    provision_settings(&root, cwd, config_dir, profile)
}

/// The directory whose `.claude.json` a launch reads.
///
/// Test: `an_unrelocated_launch_reads_the_operators_claude_json`.
pub fn claude_json_dir(config_dir: Option<&Path>) -> Option<PathBuf> {
    config_dir
        .map(Path::to_path_buf)
        .or_else(crate::core::session_record::claude_config_dir_override)
        .or_else(dirs::home_dir)
}

#[cfg(test)]
#[path = "carrier_tests.rs"]
mod tests;
