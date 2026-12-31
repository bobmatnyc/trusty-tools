//! Per-role Claude Code sandbox settings (#8928 step 5).
//!
//! Why: #8928 moves PM and agent sessions onto the Claude Code sandbox. The
//! owner's 2026-09-30 rulings on #8928: the policy lives in the project
//! `.claude/settings.json`, with `network.strictAllowlist` and the credentials
//! deny in tm's user-level settings file, because project settings ignore
//! both; the tm CLI reaches the daemon over `trusty-mpm.sock` with no
//! `allowLocalBinding`; there is no blanket `.claude/**` Write deny; and there
//! is one tmux server per workspace. The sccache socket is never allowed: the
//! sccache server runs whatever compiler a client names, outside the sandbox,
//! so sandboxed sessions build with `RUSTC_WRAPPER` empty (no sccache).
//! What: [`project_policy`] and [`user_policy`] render the two tiers for a
//! [`SandboxRole`] from explicit [`SandboxInputs`]; [`write_sandbox_settings`]
//! merges them into the project file (through `merge_settings`, under the
//! settings lock) and into the user file (under the same lock), then
//! [`verify_sandbox_settings`] reads both back and refuses the launch when
//! the merged result is not the sandbox it asked for. #10102 (step 6): every
//! launch path calls it through `sandbox_launch::apply_launch_sandbox`.
//! #12077: that entry writes nothing; an opted-in launch carries these
//! policies inline on argv instead (`crate::core::claude_sandbox`).
//! Test: `sandbox_settings_tests.rs`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::PrepError;
pub use super::sandbox_settings_verify::verify_sandbox_settings;
pub use sandbox_launch::{apply_launch_sandbox, launch_sandbox_inputs, sandbox_role_for};

// #10102: children here, not in `mod.rs`, which sits at the SLOC cap.
#[path = "sandbox_launch.rs"]
mod sandbox_launch;
#[path = "sandbox_roles.rs"]
mod sandbox_roles;

/// Which policy a session gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SandboxRole {
    /// A PM: sandboxed, and may reach its workspace's private tmux server.
    Pm,
    /// A dispatched agent: the PM policy without the tmux socket, plus the
    /// trusty-memory store deny (#14843). A worker session launches as one.
    Agent,
    /// The Architect: `sandbox.enabled: false` (it runs unsandboxed, #8928).
    Architect,
}

/// The absolute paths a policy names. The caller resolves them (step 6).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SandboxInputs {
    /// The workspace (project root) the session runs in.
    pub workspace: PathBuf,
    /// The operator's home directory.
    pub home: PathBuf,
    /// The workspace's private tmux socket, resolved (`/private/tmp/...`).
    pub tmux_socket: Option<PathBuf>,
    /// The daemon's `trusty-mpm.sock`.
    pub mpm_socket: Option<PathBuf>,
    /// #12077: the other daemon sockets a sandboxed role's CLI clients dial,
    /// each an exact socket path; never a directory or a glob.
    pub daemon_sockets: Vec<PathBuf>,
    /// The shared `CARGO_TARGET_DIR`, which cargo must be able to write.
    pub cargo_target_dir: Option<PathBuf>,
    /// The sccache server socket, when the operator runs one. Only the
    /// unsandboxed Architect gets its client env (#10102).
    pub sccache_socket: Option<PathBuf>,
    /// #13351: where the launch's user-tier cleanup may write; `Off` unless
    /// [`super::launch_sandbox_inputs`] read `TRUSTY_SANDBOX=1`.
    pub sandbox_scope: crate::core::launch_home::SandboxScope,
    /// #14843: the trusty-memory store paths the agent role denies
    /// (`crate::core::worker_sandbox::memory_store_deny_paths`); never the
    /// daemon socket or its lock files.
    pub memory_store_deny: Vec<PathBuf>,
}

impl SandboxInputs {
    /// Inputs for `workspace` under `home`, with no optional path set.
    pub fn new(workspace: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            home: home.into(),
            ..Self::default()
        }
    }
}

/// Hosts a sandboxed session may reach (#8928).
pub const ALLOWED_DOMAINS: [&str; 6] = [
    "github.com",
    "api.github.com",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "registry.npmjs.org",
];

/// Environment variables a sandboxed command never sees, delivered through the
/// user tier because project settings drop the credentials deny (#8928). `GH_TOKEN`/`GITHUB_TOKEN` are left out: `gh` in the
/// sandbox authenticates with them when a spawn sets them.
pub const DENIED_ENV_VARS: [&str; 11] = [
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "TELEGRAM_BOT_TOKEN",
    "SLACK_BOT_TOKEN",
    "SLACK_APP_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "NPM_TOKEN",
];

/// The project-tier keys for `role`: `sandbox` and the `permissions.deny`
/// entries it needs.
///
/// What: PM and Agent get `enabled`, `failIfUnavailable`,
/// `autoAllowBashIfSandboxed` and `enableWeakerNetworkIsolation` true,
/// `allowUnsandboxedCommands` false, the secret `denyRead` and trust-anchor
/// `denyWrite` lists, cargo/npm `allowWrite` entries plus the target dir, the
/// [`ALLOWED_DOMAINS`], `allowUnixSockets` naming `trusty-mpm.sock`, the
/// [`SandboxInputs::daemon_sockets`] (#12077) and — PM only — the tmux
/// socket, and `env.RUSTC_WRAPPER` set to `""`.
/// `allowLocalBinding`, `allowAllUnixSockets`, `allowAppleEvents` and
/// `filesystem.disabled` are pinned `false` (#10107), and there is no blanket
/// `.claude/**` rule (#8928 rulings). Never
/// the sccache socket: whoever connects names the compiler, and the server
/// runs it outside the sandbox, so `RUSTC_WRAPPER=""` turns sccache off (#8928
/// fix round). The Architect gets `enabled: false` only. #14843: the Agent
/// role also denies each [`SandboxInputs::memory_store_deny`] path to the
/// sandbox (`denyRead`, `denyWrite`) and to the Read and Edit rules (Edit
/// covers Write).
/// Test: `the_pm_policy_names_every_socket_and_no_local_binding`,
/// `the_agent_policy_has_no_tmux_socket`, `the_architect_policy_disables_the_sandbox`,
/// `sandboxed_roles_never_reach_the_sccache_socket`,
/// `the_project_policy_pins_the_permissive_booleans_off`,
/// `only_the_architect_gets_the_sccache_client_env`,
/// `the_agent_payload_denies_the_store_under_the_override_14843`,
/// `a_pm_payload_names_no_store_path_14843`.
pub fn project_policy(role: SandboxRole, inputs: &SandboxInputs) -> Value {
    if role == SandboxRole::Architect {
        // #10102: the unsandboxed role builds through the sccache server.
        let env: serde_json::Map<String, Value> = inputs
            .sccache_socket
            .iter()
            .flat_map(|socket| crate::core::sccache_socket::client_env(socket))
            .map(|(k, v)| (k.to_owned(), Value::String(v)))
            .collect();
        let mut policy = json!({ "sandbox": { "enabled": false } });
        if !env.is_empty() {
            policy["env"] = Value::Object(env);
        }
        return policy;
    }
    let home = &inputs.home;
    let ws = &inputs.workspace;
    // #11821 P3: tm's state sits under the configured config dir.
    let fw = crate::core::config_base::framework_root_under(home);
    let anchors = [
        fw.join("config.toml"),
        fw.join("architect-launch"),
        fw.join("twin/armed"),
    ];
    let secrets = [home.join(".ssh"), home.join(".aws"), ws.join(".env")];
    // See #14843: only the agent role (a worker) loses the memory store.
    let store: &[PathBuf] = match role {
        SandboxRole::Agent => inputs.memory_store_deny.as_slice(),
        _ => &[],
    };
    let mut allow_write = vec![
        home.join(".cargo/registry"),
        home.join(".cargo/git"),
        home.join(".npm"),
        fw.join("build-slots"),
    ];
    allow_write.extend(inputs.cargo_target_dir.iter().cloned());
    let tmux = (role == SandboxRole::Pm)
        .then_some(inputs.tmux_socket.as_ref())
        .flatten();
    // #8928 fix round: never the sccache socket — see the doc above.
    // #12077: the daemon sockets the role's CLI clients dial, by exact path.
    let sockets: Vec<&PathBuf> = tmux
        .into_iter()
        .chain(inputs.mpm_socket.as_ref())
        .chain(&inputs.daemon_sockets)
        .collect();
    let mut deny: Vec<String> = Vec::new();
    deny.extend(
        secrets[..2]
            .iter()
            .map(|p| format!("Read(/{}/**)", p.display())),
    );
    deny.push(format!("Read(/{})", secrets[2].display()));
    deny.push(format!("Edit(/{})", anchors[0].display()));
    deny.extend(
        anchors[1..]
            .iter()
            .map(|p| format!("Edit(/{}/**)", p.display())),
    );
    // #8928: exact settings files, never a blanket `.claude/**` rule.
    for file in [
        ".claude/settings.json",
        ".claude/settings.local.json",
        ".mcp.json",
    ] {
        deny.push(format!("Edit(/{})", ws.join(file).display()));
    }
    // #14843: an `Edit` rule also covers the Write tool, as for the anchors.
    for path in store {
        for tool in ["Read", "Edit"] {
            deny.push(format!("{tool}(/{})", path.display()));
            deny.push(format!("{tool}(/{}/**)", path.display()));
        }
    }
    let deny_read: Vec<PathBuf> = secrets.iter().chain(store).cloned().collect();
    let deny_write: Vec<PathBuf> = anchors.iter().chain(store).cloned().collect();
    // #10107: the permissive booleans are pinned off, so an operator's `true`
    // in the project file is replaced rather than kept by the merge.
    json!({
        "env": { "RUSTC_WRAPPER": "" },
        "permissions": { "deny": deny },
        "sandbox": {
            "enabled": true,
            "failIfUnavailable": true,
            "allowUnsandboxedCommands": false,
            "autoAllowBashIfSandboxed": true,
            "enableWeakerNetworkIsolation": true,
            "allowAppleEvents": false,
            "filesystem": {
                "disabled": false,
                "denyRead": paths(&deny_read),
                "denyWrite": paths(&deny_write),
                "allowWrite": paths(&allow_write),
            },
            "network": {
                "allowAllUnixSockets": false,
                "allowLocalBinding": false,
                "allowedDomains": ALLOWED_DOMAINS,
                "allowUnixSockets": sockets.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
            },
        },
    })
}

/// The user-tier keys for `role`: `network.strictAllowlist`, the
/// [`ALLOWED_DOMAINS`] beside it, and the credentials deny, which only the
/// user tier honors (#8928). The Architect gets nothing.
///
/// #12042: with `strictAllowlist` on, Claude Code ignores project-tier
/// `allowedDomains`, so the hosts must sit in the same tier as the flag.
/// Test: `the_user_policy_carries_strict_allowlist_and_credentials`,
/// `writing_preserves_unrelated_keys_and_verifies`.
pub fn user_policy(role: SandboxRole) -> Option<Value> {
    if role == SandboxRole::Architect {
        return None;
    }
    let env: Vec<Value> = DENIED_ENV_VARS
        .iter()
        .map(|name| json!({ "name": name, "mode": "deny" }))
        .collect();
    Some(json!({
        "sandbox": {
            // #12042: the allowlist goes with the flag that restricts it.
            "network": { "strictAllowlist": true, "allowedDomains": ALLOWED_DOMAINS },
            "credentials": { "envVars": env },
        },
    }))
}

/// Why writing or verifying the sandbox settings failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SandboxSettingsError {
    /// The project settings write failed.
    #[error("writing the project sandbox settings failed: {0}")]
    Project(#[from] PrepError),
    /// The user settings file could not be locked, read or written.
    #[error("writing the user sandbox settings `{path}` failed: {source}")]
    User {
        /// The user settings file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The workspace's role record could not be locked, read or written
    /// (#10102).
    #[error("the sandbox role record `{path}` failed: {source}")]
    Record {
        /// The record file.
        path: PathBuf,
        /// The underlying error.
        source: std::io::Error,
    },
    /// A settings file could not be read back or is not a JSON object.
    #[error("sandbox settings `{path}` cannot be read back: {why}")]
    Unreadable {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        why: String,
    },
    /// The merged settings are not the sandbox the role needs; the launch is
    /// refused.
    #[error("launch refused: {0}")]
    Refused(String),
}

/// Write `role`'s policy into the project and user tiers, then verify.
///
/// What: records `role`'s [`project_policy`] in the workspace's role record
/// and merges the record's combined policy into
/// `<workspace>/.claude/settings.json` (#10102, see
/// [`sandbox_roles::write_project_tier`]); merges [`user_policy`]
/// into `<user_config_dir>/settings.json` with [`merge_policy`] under the
/// settings lock; then runs [`verify_sandbox_settings`]. #12042: the merge
/// replaces `allowedDomains` with tm's list before verify reads it, so a user
/// file that 1.14.14 left with `strictAllowlist` and no hosts is repaired by
/// this write, and the operator's other keys are kept.
///
/// # Errors
///
/// [`SandboxSettingsError`] on a write failure or a refused read-back.
///
/// Test: `writing_preserves_unrelated_keys_and_verifies`,
/// `a_local_override_refuses_the_launch`,
/// `two_sandboxed_roles_in_one_workspace_keep_each_others_entries`,
/// `a_launch_write_repairs_a_strict_allowlist_with_no_domains`,
/// `a_failed_user_write_leaves_a_hostless_file_refused`.
pub fn write_sandbox_settings(
    role: SandboxRole,
    inputs: &SandboxInputs,
    user_config_dir: &Path,
) -> Result<(), SandboxSettingsError> {
    // #10102: the role record keeps the other roles' entries.
    sandbox_roles::write_project_tier(role, inputs)?;
    if let Some(policy) = user_policy(role) {
        let path = user_config_dir.join("settings.json");
        let user = |source| SandboxSettingsError::User {
            path: path.clone(),
            source,
        };
        std::fs::create_dir_all(user_config_dir).map_err(user)?;
        crate::core::settings_lock::with_settings_lock(&path, || {
            let mut settings = super::malformed_backup::load_settings_object(&path)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            // #12042: replaces a stale or missing `allowedDomains` (not a union key).
            merge_policy(&mut settings, &policy);
            crate::core::settings_lock::publish(&path, &settings)
        })
        .and_then(|inner| inner)
        .map_err(user)?;
    }
    verify_sandbox_settings(role, inputs, user_config_dir)
}

/// The list keys the merge unions with the operator's entries instead of
/// replacing: every deny list, and the credentials `envVars`.
const UNION_KEYS: [&str; 4] = ["deny", "denyRead", "denyWrite", "envVars"];

/// Merge `policy` into `settings` key by key (#8928 fix round).
///
/// What: an object in `policy` is merged into the object at the same key,
/// recursing, so the operator's other keys survive at every depth. A list
/// under one of [`UNION_KEYS`] gains each entry it lacks — for `envVars`
/// matched by `name`, tm's entry replacing the operator's — so an operator
/// deny is never dropped. Every other value (scalars, allow lists) is tm's
/// and replaces what was there.
/// Test: `writing_preserves_unrelated_keys_and_verifies`,
/// `operator_denies_and_env_vars_survive_a_merge`.
pub fn merge_policy(settings: &mut Value, policy: &Value) {
    merge_at(settings, policy, "");
}

/// [`merge_policy`] for the value at `key`.
fn merge_at(slot: &mut Value, policy: &Value, key: &str) {
    match policy {
        Value::Object(map) => {
            if !slot.is_object() {
                *slot = json!({});
            }
            for (k, v) in map {
                merge_at(&mut slot[k.as_str()], v, k);
            }
        }
        Value::Array(wanted) if UNION_KEYS.contains(&key) => {
            if !slot.is_array() {
                *slot = json!([]);
            }
            let Some(list) = slot.as_array_mut() else {
                return;
            };
            for entry in wanted {
                if let Some(name) = entry.get("name").filter(|_| key == "envVars") {
                    list.retain(|e| e.get("name") != Some(name));
                } else if list.contains(entry) {
                    continue;
                }
                list.push(entry.clone());
            }
        }
        other => *slot = other.clone(),
    }
}

/// Each path as a JSON string.
fn paths(list: &[PathBuf]) -> Vec<String> {
    list.iter().map(|p| p.display().to_string()).collect()
}

#[cfg(test)]
#[path = "sandbox_settings_tests.rs"]
mod tests;
