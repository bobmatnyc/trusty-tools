//! The assistants root `service install` writes into the console's plist (#13330).
//!
//! Why: the ask daemons' plists can set `TA_ASSISTANTS_DIR` and the console's
//! never did, so the console could serve plans from another assistants root.
//! What: [`carry_root`] reads the ask agents' plists, the source of truth the
//! plan runner's plist follows too (`agreed_root` in
//! `crates/trusty-assistants/src/plan/cli_run.rs`). The rule is mirrored, not
//! shared: this crate has no dependency on trusty-assistants.
//! Test: `tests` — the whole module.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use trusty_common::launchd_labels::{canonical_label, sub_label};
use trusty_common::launchd_secrets::scrub_plist_keys;

use crate::assistants_uds::{ASSISTANTS_DIR_ENV, LEGACY_ASSISTANTS_DIR_ENV};

/// Add the root the console must use to `env_vars`; the answer is a note for
/// the operator, when there is something to say.
///
/// Why: #13330 — see the module header.
/// What: the root is written as `TA_ASSISTANTS_DIR`, whichever name set it
/// ([`env_root`]). A root the `existing` console plist sets is kept, with a note when
/// the ask agents in `agents_dir` do not agree with it. Without one, the ask
/// agents' common root is added; when none sets a root, nothing is.
///
/// # Errors
///
/// When `existing` holds a root that cannot be read, or holds none and the ask
/// agents disagree or one of their plists cannot be read. `env_vars` is then
/// unchanged.
/// Test: `tests::the_ask_agents_root_is_written`,
/// `tests::a_root_set_by_hand_is_kept_and_named`,
/// `tests::ask_agents_that_disagree_are_refused`,
/// `tests::an_unreadable_ask_plist_is_refused`,
/// `tests::the_new_name_wins_over_the_old_one`.
pub(super) fn carry_root(
    env_vars: &mut Vec<(String, String)>,
    existing: Option<&str>,
    agents_dir: &Path,
) -> Result<Option<String>> {
    let kept = existing
        .map(env_root)
        .transpose()
        .map_err(|why| {
            anyhow!(
                "cannot read the assistants root from the existing plist ({why}), so it would be \
                 lost; repair the plist, then install again"
            )
        })?
        .flatten();
    let asked = ask_agents_root(agents_dir);
    let (root, note) = match (kept, asked) {
        (Some(kept), Ok(Some(theirs))) if kept == theirs => (Some(kept), None),
        (Some(kept), asked) => {
            let why = match asked {
                Ok(None) => "no ask agent sets one".to_string(),
                Ok(theirs) => format!("the ask agents use {}", shown(&theirs)),
                Err(why) => why,
            };
            let note = format!(
                "Kept the assistants root {} of the existing plist, but {why}. To follow the ask \
                 agents, remove {ASSISTANTS_DIR_ENV} from the plist, then install again.",
                kept.display()
            );
            (Some(kept), Some(note))
        }
        (None, Ok(theirs)) => (theirs, None),
        (None, Err(why)) => bail!(
            "cannot tell which assistants root ({ASSISTANTS_DIR_ENV}) the console must use: \
             {why}. Nothing was changed; repair the ask agents' plists, then install again"
        ),
    };
    if let Some(root) = root {
        env_vars.push((ASSISTANTS_DIR_ENV.to_string(), root.display().to_string()));
    }
    Ok(note)
}

/// The root every ask agent plist in `dir` sets; `Ok(None)` when none sets one
/// or there is no ask agent. `Err` names the files that disagree, or the one
/// that cannot be read. An agent that sets no root disagrees with one that does.
fn ask_agents_root(dir: &Path) -> Result<Option<PathBuf>, String> {
    let unreadable = |path: &Path, why: String| format!("cannot read {}: {why}", path.display());
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(dir, e.to_string())),
    };
    let prefix = format!(
        "{}.",
        sub_label(&canonical_label("trusty-assistants"), "ask")
    );
    let mut found: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    for entry in entries {
        let path = entry.map_err(|e| unreadable(dir, e.to_string()))?.path();
        let name = path.file_name().and_then(OsStr::to_str).unwrap_or("");
        if name.starts_with(&prefix) && name.ends_with(".plist") {
            let xml =
                std::fs::read_to_string(&path).map_err(|e| unreadable(&path, e.to_string()))?;
            let root = env_root(&xml).map_err(|why| unreadable(&path, why))?;
            found.push((path, root));
        }
    }
    found.sort();
    let Some((_, first)) = found.first() else {
        return Ok(None);
    };
    if found.iter().all(|(_, root)| root == first) {
        return Ok(first.clone());
    }
    let each: Vec<String> = found
        .iter()
        .map(|(path, root)| format!("{} uses {}", path.display(), shown(root)))
        .collect();
    Err(format!("the ask agents disagree: {}", each.join("; ")))
}

/// `root` for a message.
fn shown(root: &Option<PathBuf>) -> String {
    root.as_ref()
        .map_or("the default root".to_string(), |r| r.display().to_string())
}

/// The names of the variables in the existing plist `xml` that the new one does
/// not carry, sorted; never a value.
///
/// What: every `EnvironmentVariables` key but `PATH`, which is written anew,
/// and the variable the root came from. The old root name beside a set new one
/// is dropped, so it is named.
///
/// # Errors
///
/// When the environment block cannot be read.
/// Test: `tests::dropped_variables_are_named_without_values`.
pub(super) fn dropped_names(xml: &str) -> Result<Vec<String>, String> {
    let keys: Vec<String> = xml
        .split("<key>")
        .skip(1)
        .filter_map(|rest| rest.split_once("</key>"))
        .map(|(key, _)| key.trim().to_string())
        .collect();
    // The shared reader answers only the keys inside the environment dict.
    let mut names = scrub_plist_keys(xml, &keys)
        .map_err(|e| e.to_string())?
        .keys;
    let legacy_used = env_value(xml, ASSISTANTS_DIR_ENV)?.is_none();
    names.retain(|name| {
        name != "PATH"
            && name != ASSISTANTS_DIR_ENV
            && !(legacy_used && name == LEGACY_ASSISTANTS_DIR_ENV)
    });
    names.sort();
    names.dedup();
    Ok(names)
}

/// The root a plist sets, as the console and `ta` read it: `TA_ASSISTANTS_DIR`,
/// then `TAGENT_ASSISTANTS_DIR` when the first is absent or empty.
/// Test: `tests::the_old_name_counts_in_the_ask_plists`,
/// `tests::the_old_name_counts_in_the_console_plist`.
fn env_root(xml: &str) -> Result<Option<PathBuf>, String> {
    let value = match env_value(xml, ASSISTANTS_DIR_ENV)? {
        Some(value) => Some(value),
        None => env_value(xml, LEGACY_ASSISTANTS_DIR_ENV)?,
    };
    Ok(value.map(PathBuf::from))
}

/// The value a plist's `EnvironmentVariables` sets for `key`; an empty one is
/// none. `Err` says why it cannot be read, and never quotes the plist.
fn env_value(xml: &str, key: &str) -> Result<Option<String>, String> {
    if !xml.contains("</plist>") {
        return Err("it is not a complete XML plist".to_string());
    }
    // The shared reader checks the dict and finds the key inside it only.
    let read = scrub_plist_keys(xml, &[key.to_string()]).map_err(|e| e.to_string())?;
    if read.keys.is_empty() {
        return Ok(None);
    }
    let tag = format!("<key>{key}</key>");
    let value = xml
        .split_once("<key>EnvironmentVariables</key>")
        .and_then(|(_, env)| env.split_once(tag.as_str()))
        .and_then(|(_, rest)| rest.trim_start().strip_prefix("<string>"))
        .and_then(|rest| rest.split_once("</string>"))
        .map(|(raw, _)| unescape(raw))
        .ok_or_else(|| format!("its {key} is not a plain string"))?;
    Ok(Some(value).filter(|v| !v.is_empty()))
}

/// The text of a plist `<string>`, its XML entities replaced.
/// Test: `tests::the_ask_agents_root_is_written`.
pub(super) fn unescape(raw: &str) -> String {
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
#[path = "assistants_root_tests.rs"]
mod tests;
