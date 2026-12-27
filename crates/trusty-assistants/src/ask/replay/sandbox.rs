//! The per-replay sandbox copy of an assistant home (#14169).
//!
//! Why: the engine reads and writes its home; a replay must not change the
//! real one, and its copy must stay inside the home rather than in `/tmp` or
//! any shared path.
//! What: [`Sandbox::create`] first reaps stale sandboxes ([`reap_stale`]),
//! then makes `<home>/.replay-<uuid>/` with the home's permissions, holding a
//! locked [`SANDBOX_MARKER`] file, a `.gitignore` of `*` and an empty
//! `servers.toml`. Into `<that>/<id>/` it copies an ALLOW list, nothing else:
//! - `instructions.md`, byte for byte with its permissions;
//! - `config.toml` with only the top-level keys [`CONFIG_KEYS`], and inside
//!   them no key naming a secret, env value or endpoint ([`SECRET_PARTS`]);
//!   `[ask]` names the replay's local model in place of the home's own;
//! - `stores/ask-turns.jsonl`, written fresh with the turns before the
//!   replayed one (the real `stores/` is never copied).
//!
//! [`Sandbox::remove`] deletes the whole sandbox; dropping an unremoved one
//! deletes it too.
//! Test: `super::super::tests::replay_tests::a_replay_leaves_the_home_unchanged_and_removes_its_sandbox`,
//! `super::super::tests::replay_tests::the_sandbox_copies_only_the_allow_list`,
//! `super::super::tests::replay_tests::a_stale_sandbox_is_reaped_and_a_live_one_is_kept`.

use std::fs;
use std::path::{Path, PathBuf};

use super::ReplayError;
use crate::ask::turn_log::{TurnLog, TurnRecord};
use crate::assistants::AssistantHome;

/// Name prefix of a sandbox directory inside a home.
pub(crate) const SANDBOX_PREFIX: &str = ".replay-";

/// The file that marks a directory as a replay sandbox; a live replay holds
/// an exclusive lock on it, so an unlocked one is stale.
pub(crate) const SANDBOX_MARKER: &str = ".replay-sandbox";

/// The top-level `config.toml` keys a sandbox keeps; `[mcp]`, `[memory]`,
/// `project_dir`, `[gworkspace]` and every other key are dropped.
pub(crate) const CONFIG_KEYS: &[&str] = &["id", "display_name", "ask", "grants"];

/// A kept key whose lowercased name holds any of these is dropped.
pub(crate) const SECRET_PARTS: &[&str] = &[
    "key",
    "token",
    "secret",
    "password",
    "credential",
    "env",
    "header",
    "url",
];

/// One replay's sandbox; removed on [`Sandbox::remove`] or drop.
pub(super) struct Sandbox {
    root: PathBuf,
    home: AssistantHome,
    removed: bool,
    /// The locked marker; the lock ends with the process, so a crashed
    /// replay's sandbox is reapable.
    _marker: Option<fs::File>,
}

impl Sandbox {
    /// A sandbox copy of `home` whose turn log holds `prior` and whose
    /// `[ask] model` is `model`.
    pub(super) fn create(
        home: &AssistantHome,
        prior: &[TurnRecord],
        model: &str,
    ) -> Result<Self, ReplayError> {
        // #14169: a killed replay skips `Drop`; its copy is reaped here.
        reap_stale(home);
        let perms = fs::metadata(home.path())
            .map_err(failed(home.path()))?
            .permissions();
        let root = home
            .path()
            .join(format!("{SANDBOX_PREFIX}{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).map_err(failed(&root))?;
        // #14169: from here on, any error drops the guard, which deletes it.
        let mut sandbox = Self {
            home: AssistantHome::under(&root, home.id().clone()),
            root,
            removed: false,
            _marker: None,
        };
        fs::set_permissions(&sandbox.root, perms.clone()).map_err(failed(&sandbox.root))?;
        let marker = sandbox.root.join(SANDBOX_MARKER);
        let file = fs::File::create(&marker).map_err(failed(&marker))?;
        file.lock().map_err(failed(&marker))?;
        sandbox._marker = Some(file);
        // #14169: a leftover copy can never be committed from a parent tree.
        let ignore = sandbox.root.join(".gitignore");
        fs::write(&ignore, "*\n").map_err(failed(&ignore))?;
        let to = sandbox.home.path().to_path_buf();
        fs::create_dir(&to).map_err(failed(&to))?;
        fs::set_permissions(&to, perms).map_err(failed(&to))?;
        copy_allowed(home, &sandbox.home, model)?;
        let log = TurnLog::for_home(&sandbox.home);
        for turn in prior {
            log.append(turn).map_err(ReplayError::SandboxLog)?;
        }
        let servers = sandbox.servers_toml();
        fs::write(&servers, "").map_err(failed(&servers))?;
        Ok(sandbox)
    }

    /// The sandbox home the engine runs in.
    pub(super) fn home(&self) -> &AssistantHome {
        &self.home
    }

    /// The empty MCP server list the engine is pointed at.
    pub(super) fn servers_toml(&self) -> PathBuf {
        self.root.join("servers.toml")
    }

    /// Where the resolved MCP server list stands while it is read (#14169).
    pub(super) fn resolved_toml(&self) -> PathBuf {
        self.root.join("resolved-servers.toml")
    }

    /// Delete the whole sandbox.
    pub(super) fn remove(mut self) -> Result<(), ReplayError> {
        fs::remove_dir_all(&self.root).map_err(failed(&self.root))?;
        // #14169: only after the delete succeeded; else `Drop` retries it.
        self.removed = true;
        Ok(())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if self.removed {
            return;
        }
        if let Err(e) = fs::remove_dir_all(&self.root) {
            tracing::warn!(path = %self.root.display(), error = %e, "replay: sandbox not removed");
        }
    }
}

/// Delete every `.replay-*` directory in `home` whose [`SANDBOX_MARKER`] no
/// live replay holds locked. A directory without the marker, a symlink, or a
/// marker another replay holds is left alone.
fn reap_stale(home: &AssistantHome) {
    let Ok(entries) = fs::read_dir(home.path()) else {
        return;
    };
    for entry in entries.flatten() {
        let named = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(SANDBOX_PREFIX));
        if !named || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let dir = entry.path();
        let Ok(marker) = fs::File::open(dir.join(SANDBOX_MARKER)) else {
            continue;
        };
        if marker.try_lock().is_err() {
            continue;
        }
        if let Err(e) = fs::remove_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %e, "replay: stale sandbox not reaped");
        }
    }
}

/// Copy the allow list of `home` into `sandbox` (see the module doc).
fn copy_allowed(
    home: &AssistantHome,
    sandbox: &AssistantHome,
    model: &str,
) -> Result<(), ReplayError> {
    let from = home.instructions_path();
    if from.is_file() {
        fs::copy(&from, sandbox.instructions_path()).map_err(failed(&from))?;
    }
    let from = home.config_path();
    if let Ok(meta) = fs::metadata(&from) {
        let raw = fs::read_to_string(&from).map_err(failed(&from))?;
        let kept = kept_config(&raw, model).ok_or_else(|| ReplayError::Config(from.clone()))?;
        let to = sandbox.config_path();
        fs::write(&to, kept).map_err(failed(&to))?;
        fs::set_permissions(&to, meta.permissions()).map_err(failed(&to))?;
    }
    let stores = home.stores_dir();
    if let Ok(meta) = fs::metadata(&stores) {
        let to = sandbox.stores_dir();
        fs::create_dir(&to).map_err(failed(&to))?;
        fs::set_permissions(&to, meta.permissions()).map_err(failed(&to))?;
    }
    Ok(())
}

/// `raw` with only [`CONFIG_KEYS`] at the top and no [`SECRET_PARTS`] key
/// anywhere below them, and `model` as the only `[ask]` model; `None` when
/// `raw` is not TOML.
/// Test: `super::super::tests::replay_local_tests::the_homes_own_provider_is_never_used`.
pub(crate) fn kept_config(raw: &str, model: &str) -> Option<String> {
    let table: toml::Table = raw.parse().ok()?;
    let mut kept: toml::Table = table
        .into_iter()
        .filter(|(key, _)| CONFIG_KEYS.contains(&key.as_str()))
        .map(|(key, value)| (key, scrubbed(value)))
        .collect();
    // #14169: a kept `lemonade/` model without its dropped `base_url` would
    // fail every replay, and a cloud model is never the one that runs.
    let ask = kept
        .entry("ask")
        .or_insert_with(|| toml::Value::Table(toml::Table::new()));
    if let Some(ask) = ask.as_table_mut() {
        ask.remove("brief_model");
        ask.insert("model".into(), model.into());
    }
    toml::to_string(&kept).ok()
}

/// `value` with every [`SECRET_PARTS`] key removed, at any depth.
fn scrubbed(value: toml::Value) -> toml::Value {
    match value {
        toml::Value::Table(table) => toml::Value::Table(
            table
                .into_iter()
                .filter(|(key, _)| !secret(key))
                .map(|(key, value)| (key, scrubbed(value)))
                .collect(),
        ),
        toml::Value::Array(items) => toml::Value::Array(items.into_iter().map(scrubbed).collect()),
        other => other,
    }
}

fn secret(key: &str) -> bool {
    let key = key.to_lowercase();
    SECRET_PARTS.iter().any(|part| key.contains(part))
}

/// Map an I/O error at `path` to [`ReplayError::Sandbox`].
fn failed(path: &Path) -> impl FnOnce(std::io::Error) -> ReplayError + '_ {
    move |source| ReplayError::Sandbox {
        path: path.to_path_buf(),
        source,
    }
}
