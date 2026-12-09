//! Path facts for the minimal pm-guard (#11431): resolution, canonical
//! form, the trust-anchor list (rule 1) and the protected-path list (rule 2).
//!
//! Why: a rule that compares spelled paths is beaten by a symlink, a `..` or
//! a `$F`; one that compares canonical paths is not.
//! What: [`resolve`] joins and normalises lexically, [`canon`] resolves
//! symlinks through the longest existing ancestor, [`is_trust_anchor`] and
//! [`hits_protected`] test a canonical path.
//! Test: `facts_tests.rs` (`anchors_resolve_through_symlinks`,
//! `protected_covers_ancestors_and_globbed_contents`).

use std::path::{Component, Path, PathBuf};

use trusty_common::install_paths::{MPM_DIR_NAME, TOOLS_DIR_NAME};

/// Join `word` to `cwd` when relative and drop `.`/`..` lexically.
pub(crate) fn resolve(cwd: &Path, word: &str) -> PathBuf {
    let joined = cwd.join(word);
    let mut out = PathBuf::new();
    for part in joined.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The canonical path: symlinks resolved on the longest existing ancestor.
///
/// Why: a Write may create a file that does not exist yet, and
/// `std::fs::canonicalize` refuses a missing path.
/// What: canonicalises the deepest existing ancestor and re-appends the rest.
/// Test: `anchors_resolve_through_symlinks`.
pub(crate) fn canon(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&cur) {
            return rest.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (cur.file_name().map(ToOwned::to_owned), cur.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                cur = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// Rule 1: is the canonical `path` a trust anchor?
///
/// Why: these files decide whether the guard runs and what it runs as.
/// What: any `.claude/settings*.json`, the `tm`/`trusty-mpm` binaries in
/// `~/.cargo/bin`, `~/.trusty-mpm/config.toml`, `~/.trusty-tools/trusty-mpm/config.yaml`, and a trusty launchd
/// job, `~/Library/LaunchAgents/com.trusty.*.plist` ([`is_trusty_job`]). #12419: every
/// other LaunchAgents file and `.plist` under `~/Library` is no longer an anchor. `no_guard_entry` excludes
/// a project-tier settings write the caller knows touches no guard hook entry.
/// #12420: rule 1 clears a trusty job plist for the bound Architect (`rules::r1_path`).
/// Test: `r1_flags_writes_to_each_anchor`, `a_launch_agent_outside_the_trusty_jobs_is_writable_12419`,
/// `a_trusty_launch_agent_write_is_still_refused_12419`.
pub(crate) fn is_trust_anchor(path: &Path, home: &Path, no_guard_entry: bool) -> bool {
    let home = canon(home);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let parent = path.parent().unwrap_or(Path::new("/"));
    if parent.file_name().is_some_and(|p| p == ".claude")
        && name.starts_with("settings")
        && name.ends_with(".json")
    {
        return parent == home.join(".claude") || !no_guard_entry;
    }
    let cargo_bin = home.join(".cargo/bin");
    // #11821 P3: the configured config dir's anchors too, and install.toml,
    // which relocates that dir; the `$HOME` anchors stay for a broken file.
    let cfg = canon(&trusty_mpm::core::config_base::config_base_under(&home));
    // #11821: the dir names come from the shared install_paths constants.
    (parent == cargo_bin && matches!(name, "tm" | "trusty-mpm"))
        || path == home.join(MPM_DIR_NAME).join("config.toml")
        || path == home.join(TOOLS_DIR_NAME).join("trusty-mpm/config.yaml")
        || path == cfg.join(MPM_DIR_NAME).join("config.toml")
        || path == cfg.join(TOOLS_DIR_NAME).join("trusty-mpm/config.yaml")
        || path == trusty_common::install_paths::install_file_path(&home)
        // #12419: only tm's own jobs, not every LaunchAgents file or `~/Library` plist.
        || is_trusty_job(path, &home)
}

/// [`is_trusty_job`] against `home` made canonical, as [`is_trust_anchor`]
/// does: the anchor rule 1 clears for the bound Architect (#12420).
/// Test: `a_non_ascii_trusty_lookalike_stays_refused_for_the_bound_architect_12420`.
pub(crate) fn is_trusty_launch_job(path: &Path, home: &Path) -> bool {
    // #12420: a non-ASCII or non-UTF-8 name is an anchor only to fail closed
    // (#12419); the exemption never clears it.
    let ascii = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(str::is_ascii);
    // #12420: and only in the real LaunchAgents directory, both resolved; a
    // folded spelling the filesystem does not resolve there is a lookalike.
    let home = canon(home);
    let real = |dir: &Path| std::fs::canonicalize(dir).ok();
    let in_agents = path.parent().and_then(real).is_some_and(|parent| {
        real(&home.join("Library/LaunchAgents")).is_some_and(|agents| agents == parent)
    });
    ascii && in_agents && is_trusty_job(path, &home)
}

/// Whether the canonical `path` could be a trusty launchd job plist,
/// `~/Library/LaunchAgents/com.trusty.<x>.plist` (#12419).
///
/// Why: a launchd job runs outside the guard (#8439), so tm's own job files
/// stay anchors; a third-party job (`com.<vendor>.<x>.plist`) and a backup
/// (`*.plist.bak-*`) are not tm's, and protecting every file in the directory
/// refused routine installs.
/// What: the parent is `~/Library/LaunchAgents` and the file name, compared
/// ASCII case-insensitively as APFS does, could be `com.trusty.<x>.plist`.
/// A name with a glob (`*`, `?`, `[`) is matched by its literal ends: the text
/// before the first glob must agree with `com.trusty.` and the text after the
/// last with `.plist`, so `*.plist` and `com.trusty*` count and
/// `com.vendor.*.plist` does not. A name that is not UTF-8, or not pure
/// ASCII (APFS folds `ſ` to `s`), counts.
/// Test: `a_trusty_launch_agent_write_is_still_refused_12419`,
/// `a_launch_agent_outside_the_trusty_jobs_is_writable_12419`,
/// `a_non_ascii_launch_agent_name_is_refused_12419`.
fn is_trusty_job(path: &Path, home: &Path) -> bool {
    const PREFIX: &str = "com.trusty.";
    const SUFFIX: &str = ".plist";
    let agents = home.join("Library/LaunchAgents");
    let parent = path.parent().unwrap_or(Path::new("/"));
    // #12419 fix round: judged by what the directory resolves to.
    if !is_agents_dir(parent, &agents) {
        return false;
    }
    let Some(name) = path.file_name() else {
        return false;
    };
    let Some(name) = name.to_str() else {
        return true;
    };
    // #12419 fix round: APFS folds non-ASCII letters too (`ſ` to `s`), so a
    // name that is not pure ASCII could open a trusty job; fail closed.
    if !name.is_ascii() {
        return true;
    }
    let name = name.to_ascii_lowercase();
    match (name.find(['*', '?', '[']), name.rfind(['*', '?', '[', ']'])) {
        (Some(first), Some(last)) => {
            let (head, tail) = (&name[..first], &name[last + 1..]);
            (PREFIX.starts_with(head) || head.starts_with(PREFIX))
                && (SUFFIX.ends_with(tail) || tail.ends_with(SUFFIX))
        }
        _ => name.starts_with(PREFIX) && name.ends_with(SUFFIX),
    }
}

/// Whether `parent` is, or could be, the `agents` directory (#12419 fix round).
///
/// Why: APFS folds case and some non-ASCII letters (`LaunchAgentſ`), so a
/// spelling compare misses a directory the filesystem resolves to the real one.
/// What: an ASCII-case-insensitive match counts; otherwise both are stat'ed and
/// the same device and inode count. A `parent` that does not exist counts when
/// each component matches `agents` ASCII-case-insensitively or is not ASCII; a
/// stat that fails for any other reason counts (fail closed).
/// Test: `a_folded_launch_agents_dir_is_refused_12419`,
/// `a_non_ascii_dir_outside_the_launch_agents_is_writable_12419`,
/// `an_unstatable_launch_agent_dir_is_refused_12419`.
fn is_agents_dir(parent: &Path, agents: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    if parent.as_os_str().eq_ignore_ascii_case(agents.as_os_str()) {
        return true;
    }
    match std::fs::metadata(parent) {
        Ok(p) => std::fs::metadata(agents).is_ok_and(|a| (a.dev(), a.ino()) == (p.dev(), p.ino())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let (p, a): (Vec<_>, Vec<_>) =
                (parent.components().collect(), agents.components().collect());
            p.len() == a.len()
                && p.iter().zip(&a).all(|(p, a)| {
                    let (p, a) = (p.as_os_str(), a.as_os_str());
                    p.eq_ignore_ascii_case(a) || !p.to_str().is_some_and(str::is_ascii)
                })
        }
        Err(_) => true,
    }
}

/// Rule 2: would removing canonical `target` remove a protected path?
///
/// Why: deleting a parent deletes the child, so an ancestor of the home dir
/// or of a repo root is as protected as the root itself.
/// What: `true` when `target` equals or contains any of `protected`. A
/// target with a glob (`~/*`) is judged by the directory before the glob:
/// emptying a protected directory counts.
/// Test: `protected_covers_ancestors_and_globbed_contents`.
pub(crate) fn hits_protected(target: &Path, protected: &[PathBuf]) -> bool {
    let globbed = target.components().position(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| s.contains(['*', '?', '[']))
    });
    let base: PathBuf = match globbed {
        Some(i) => target.components().take(i).collect(),
        None => target.to_path_buf(),
    };
    let base = canon(&base);
    protected.iter().any(|p| canon(p).starts_with(&base))
}
