//! The rig table: the per-installation names the Architect scripts hard-code (#12277).
//!
//! Why: eighteen generic scripts carry a table of one installation's own
//! names (organisations, repos, session names, gh account directories, a
//! build-runner log). A port that copies them ships one user's rig to every
//! user. Every port reads these values from this one table instead, and the
//! repository holds no real value: each default is empty.
//! What: [`load_rig`] reads `<root>/local/rig.json`, or the file
//! `ARCHITECT_RIG_CONFIG` names (which must exist), with the same reader and
//! the same error shape as [`super::load`]: a missing or blank file at the
//! default path yields [`Rig::default`]; malformed JSON, a wrong type or an
//! unknown key is a [`ConfigError`] that names the path and the key, never
//! the value. No environment variable overrides a single key.
//!
//! | Key | Type | Python constant (script) |
//! |---|---|---|
//! | `watched_repos` | list of `owner/name` | `WATCHED` (track_gh.py) |
//! | `priority_repos` | list of `owner/name` | `PRIORITY` (dashboard_build.py) |
//! | `gh_config_dirs` | owner or handle to gh config dir | `GH_DIRS` (track_gh.py, project_lifecycle_ports.py); the second account's dir and its owner set (dashboard_build.py, dashboard_cancel.py) |
//! | `gh_config_dir_default` | gh config dir | the main account's dir, the fallback (dashboard_build.py, dashboard_cancel.py) |
//! | `production_sessions` | list of session names | `CRITICAL` (chat_decommission.py), `PROD_CRITICAL` (secondary_users.py), `PRODUCTION` (work_driver.py) |
//! | `factory_sessions` | list of session names | `FACTORY_EXTRA` (factory_tasks.py) |
//! | `factory_sender_aliases` | session name to list of sender names | `SENDER_ALIASES` (factory_tasks.py) |
//! | `work_driver_skip` | list of session globs | the rig names in `SKIP_GLOBS` (work_driver.py); the program keeps its own `tm-architect*` |
//! | `parked_projects` | list of project paths | `PARKED_PROJECTS` (il_dashboard_sync.py) |
//! | `default_orgs` | repo name to GitHub org | `DEFAULT_ORGS` (chat_thread.py) |
//! | `own_projects` | list of project names | `OWN_PROJECTS` (dashboard-db.py; ported in `dashboard/pydb/checks.rs`) |
//! | `org_palace` | memory palace name | the extra palace for flagged projects (ruling_pack.py; ported in `ruling_pack/pack.rs`) |
//! | `owner_handles` | list of names | the owner's handle in `OWNER_WHO` (work_driver.py) |
//! | `runner_name` | build-runner label | the build runner named in gate reports (dashboard_build.py) |
//! | `runner_jobs_log` | path | the runner's job log (dashboard_build.py) |
//! | `boards` | list of board objects | `BOARDS` (board_feed.py; parsed in `rig_boards.rs`, #12299) |
//!
//! No key, by design: the transcript directories of dream_catchup.py,
//! model_compare.py and chat-serve.py derive from `claude_config_dir` and the
//! checkout ([`crate::self_ctx::transcript_dir_for`]); chat-serve.py's
//! `LIVE_REPO` is the checkout root; the home paths in the dash-footer-stop.sh
//! and pending-answers-hook.sh wrappers go when the hooks call the binary;
//! model_compare.py's model ids go with that one-off script.
//! gh-session-track.py's `DEFAULT_REPO` is the first `repos` entry of
//! `local/architect.json` already.
//! factory_tasks.py's `ACTIONS` has none: each factory item carries its own
//! `actions`, which the cue reads (#12301).
//! Test: `rig_missing_file_is_empty_defaults`, `rig_reads_every_key`,
//! `rig_refuses_bad_type_without_the_value`, `rig_gh_config_dir_for_folds_case`.

use std::collections::BTreeMap;
use std::path::Path;

use super::{ConfigError, Env, expand_home, fail, read, set};
use crate::pyjson_load::PyValue;

/// The variable that names the rig file; when set, the file must exist.
pub const RIG_ENV: &str = "ARCHITECT_RIG_CONFIG";

/// The rig table; every field is empty unless the file sets it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rig {
    /// The file read (or that would have been).
    pub path: String,
    /// `watched_repos`.
    pub watched_repos: Vec<String>,
    /// `priority_repos`.
    pub priority_repos: Vec<String>,
    /// `gh_config_dirs`, keys lower-cased.
    pub gh_config_dirs: BTreeMap<String, String>,
    /// `gh_config_dir_default`, `""` when unset.
    pub gh_config_dir_default: String,
    /// `production_sessions`.
    pub production_sessions: Vec<String>,
    /// `factory_sessions`.
    pub factory_sessions: Vec<String>,
    /// `factory_sender_aliases`: the other names a session reports under.
    pub factory_sender_aliases: BTreeMap<String, Vec<String>>,
    /// `work_driver_skip`.
    pub work_driver_skip: Vec<String>,
    /// `parked_projects`.
    pub parked_projects: Vec<String>,
    /// `default_orgs`.
    pub default_orgs: BTreeMap<String, String>,
    /// `own_projects`.
    pub own_projects: Vec<String>,
    /// `org_palace`, `""` when unset.
    pub org_palace: String,
    /// `owner_handles`.
    pub owner_handles: Vec<String>,
    /// `runner_name`, `""` when unset.
    pub runner_name: String,
    /// `runner_jobs_log`, `""` when unset.
    pub runner_jobs_log: String,
    /// `boards`: the Project boards `board_feed` polls (#12299).
    pub boards: Vec<super::RigBoard>,
}

const LISTS: [&str; 8] = [
    "watched_repos",
    "priority_repos",
    "production_sessions",
    "factory_sessions",
    "work_driver_skip",
    "parked_projects",
    "own_projects",
    "owner_handles",
];
const MAPS: [&str; 2] = ["gh_config_dirs", "default_orgs"];
const STRINGS: [&str; 4] = [
    "gh_config_dir_default",
    "org_palace",
    "runner_name",
    "runner_jobs_log",
];

impl Rig {
    /// The gh config dir for a repo owner (case folded), else the default;
    /// `~` expanded with `home`. `None` when neither is set.
    pub fn gh_config_dir_for(&self, owner: &str, home: Option<&str>) -> Option<String> {
        let dir = self
            .gh_config_dirs
            .get(&owner.to_lowercase())
            .unwrap_or(&self.gh_config_dir_default);
        (!dir.is_empty()).then(|| expand_home(dir, home))
    }

    fn list_mut(&mut self, key: &str) -> Option<&mut Vec<String>> {
        Some(match key {
            "watched_repos" => &mut self.watched_repos,
            "priority_repos" => &mut self.priority_repos,
            "production_sessions" => &mut self.production_sessions,
            "factory_sessions" => &mut self.factory_sessions,
            "work_driver_skip" => &mut self.work_driver_skip,
            "parked_projects" => &mut self.parked_projects,
            "own_projects" => &mut self.own_projects,
            "owner_handles" => &mut self.owner_handles,
            _ => return None,
        })
    }

    fn string_mut(&mut self, key: &str) -> Option<&mut String> {
        Some(match key {
            "gh_config_dir_default" => &mut self.gh_config_dir_default,
            "org_palace" => &mut self.org_palace,
            "runner_name" => &mut self.runner_name,
            "runner_jobs_log" => &mut self.runner_jobs_log,
            _ => return None,
        })
    }
}

fn strings(path: &str, key: &str, value: &PyValue) -> Result<Vec<String>, ConfigError> {
    let PyValue::List(items) = value else {
        return Err(fail(path, key, "a list of strings"));
    };
    items
        .iter()
        .map(|v| match v {
            PyValue::Str(s) => Ok(s.clone()),
            _ => Err(fail(path, key, "a list of strings")),
        })
        .collect()
}

fn mapping(
    path: &str,
    key: &str,
    value: &PyValue,
    fold: bool,
) -> Result<BTreeMap<String, String>, ConfigError> {
    let PyValue::Dict(pairs) = value else {
        return Err(fail(path, key, "an object of name -> string"));
    };
    let mut out = BTreeMap::new();
    for (k, v) in pairs {
        let PyValue::Str(s) = v else {
            return Err(fail(path, &format!("{key}.{k}"), "a string"));
        };
        out.insert(if fold { k.to_lowercase() } else { k.clone() }, s.clone());
    }
    Ok(out)
}

/// `factory_sender_aliases`: an object of name to a list of strings.
fn lists(
    path: &str,
    key: &str,
    value: &PyValue,
) -> Result<BTreeMap<String, Vec<String>>, ConfigError> {
    let PyValue::Dict(pairs) = value else {
        return Err(fail(path, key, "an object of name -> list of strings"));
    };
    pairs
        .iter()
        .map(|(k, v)| Ok((k.clone(), strings(path, &format!("{key}.{k}"), v)?)))
        .collect()
}

/// `<root>/local/rig.json`, or the file [`RIG_ENV`] names.
pub fn rig_path(root: &Path, env: Env<'_>) -> String {
    if let Some(p) = set(env, RIG_ENV) {
        return p;
    }
    root.join("local/rig.json").to_string_lossy().into_owned()
}

/// Reads the rig table.
///
/// Why: see the module doc; later ports read rig names only from here.
/// What: keys are checked in file order; the first bad key is the error.
/// Test: `rig_reads_every_key`, `rig_refuses_bad_type_without_the_value`,
/// `rig_missing_file_is_empty_defaults`.
///
/// # Errors
/// [`ConfigError`]: unreadable or malformed file, a missing
/// `ARCHITECT_RIG_CONFIG` file, an unknown key, or a value of the wrong type.
pub fn load_rig(root: &Path, env: Env<'_>) -> Result<Rig, ConfigError> {
    let path = rig_path(root, env);
    let required = set(env, RIG_ENV).is_some();
    let data = read(&path, required).map_err(|e| {
        // `read` names ARCHITECT_CONFIG; this file has its own variable.
        ConfigError(e.0.replace("ARCHITECT_CONFIG", RIG_ENV))
    })?;
    let mut rig = Rig {
        path: path.clone(),
        ..Rig::default()
    };
    for (key, value) in &data {
        if LISTS.contains(&key.as_str()) {
            let got = strings(&path, key, value)?;
            if let Some(slot) = rig.list_mut(key) {
                *slot = got;
            }
        } else if MAPS.contains(&key.as_str()) {
            let got = mapping(&path, key, value, key == "gh_config_dirs")?;
            if key == "gh_config_dirs" {
                rig.gh_config_dirs = got;
            } else {
                rig.default_orgs = got;
            }
        } else if STRINGS.contains(&key.as_str()) {
            let PyValue::Str(s) = value else {
                return Err(fail(&path, key, "a string"));
            };
            if let Some(slot) = rig.string_mut(key) {
                slot.clone_from(s);
            }
        } else if key == "factory_sender_aliases" {
            // #12301 gap 1: factory_tasks.py's SENDER_ALIASES.
            rig.factory_sender_aliases = lists(&path, key, value)?;
        } else if key == "boards" {
            // #12299: board_feed.py's BOARDS table.
            rig.boards = super::rig_boards::parse_boards(&path, value)?;
        } else {
            return Err(ConfigError(format!("{path}: {key}: is not a rig key")));
        }
    }
    Ok(rig)
}
