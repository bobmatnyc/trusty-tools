//! The home every launch-time write and sandbox policy names (#11077, #10102).
//!
//! Why: the `tm` binary's launch files and the daemon's managed-spawn sandbox
//! must resolve the same, sandbox-aware home, independent of the config base
//! that `TRUSTY_MPM_CONFIG_DIR` or `install.toml` can move off `$HOME`.
//! What: [`resolve_launch_home`] is the pure core; [`sandbox_launch_home`]
//! reads the process env.
//! Test: `a_split_config_base_launch_writes_no_sandbox_12077`,
//! `sandboxed_launch_home_is_the_sandbox_home_not_the_process_home`.

use std::path::{Path, PathBuf};

/// The user home a launch's sandbox policy names (#10102).
///
/// Why: since #11821 P3 the framework root sits under the config base, which
/// `TRUSTY_MPM_CONFIG_DIR` or `install.toml` can move off `$HOME`; a home
/// derived from that root left the real `~/.ssh` and `~/.aws` readable.
/// What: [`resolve_launch_home`] over the process env and `dirs::home_dir()`.
/// #12077: `None` when no home resolves; enforcement is off, so a missing home
/// is no longer a refusal.
/// Test: `a_split_config_base_launch_writes_no_sandbox_12077`.
pub fn sandbox_launch_home() -> Result<Option<PathBuf>, String> {
    resolve_launch_home(
        std::env::var_os("TRUSTY_SANDBOX").as_deref(),
        std::env::var_os(trusty_common::DATA_DIR_OVERRIDE_ENV).as_deref(),
        dirs::home_dir(),
    )
}

/// The home every launch-time write goes under, with the env passed in.
///
/// Why (#11077): a sandboxed client (`TRUSTY_SANDBOX=1`, the env
/// `scripts/sandbox_daemon.sh` sets up) must never write or name its own
/// `$HOME`; tests must not mutate process-global env.
/// What: `sandbox` exactly `1` gives `<parent of data_override>/home`, the
/// layout `sandbox_daemon.sh` creates; an unset, relative or rootless override
/// is an error, never a fall back to `home` (Fail-Open Check). Otherwise `home`.
/// Test: `sandboxed_launch_home_is_the_sandbox_home_not_the_process_home`,
/// `sandboxed_launch_home_refuses_without_a_data_override`,
/// `unsandboxed_launch_home_is_the_process_home`.
pub fn resolve_launch_home(
    sandbox: Option<&std::ffi::OsStr>,
    data_override: Option<&std::ffi::OsStr>,
    home: Option<PathBuf>,
) -> Result<Option<PathBuf>, String> {
    // #11077: the sandbox flag routes every launch-time write into the sandbox.
    // #13351: one mapping, shared with every caller holding a [`SandboxScope`].
    sandbox_scope_in(sandbox, data_override).launch_home(home)
}

/// The sandbox dir `scripts/sandbox_daemon.sh` laid out, from the env passed in.
///
/// What: `Ok(None)` unless `sandbox` is exactly `1`; then the parent of an
/// absolute `data_override`, or an error naming the variable (Fail-Open Check,
/// #11077, #13351).
/// Test: `sandboxed_launch_home_refuses_without_a_data_override`.
fn sandbox_root_in(
    sandbox: Option<&std::ffi::OsStr>,
    data_override: Option<&std::ffi::OsStr>,
) -> Result<Option<PathBuf>, String> {
    if sandbox != Some(std::ffi::OsStr::new("1")) {
        return Ok(None);
    }
    let data = data_override
        .filter(|raw| !raw.is_empty())
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            "TRUSTY_SANDBOX=1 but TRUSTY_DATA_DIR_OVERRIDE is not an absolute path; \
             refusing to write launch files under the real home (#11077)"
                .to_owned()
        })?;
    let root = data
        .parent()
        .filter(|parent| parent.parent().is_some())
        .ok_or_else(|| {
            format!(
                "TRUSTY_DATA_DIR_OVERRIDE={} has no sandbox dir above it; refusing to \
                 write launch files under the real home (#11077)",
                data.display()
            )
        })?;
    Ok(Some(root.to_path_buf()))
}

/// Which paths a launch-time user-tier write may touch (#13351).
///
/// Why: #13351 — a sandboxed `tm session start` ran the #12077 `statusLine`
/// migration against the operator's live `claude-config/settings.json`. The
/// client inherits the caller's `CLAUDE_CONFIG_DIR` (and may run with
/// `HOME=<sandbox>/home`), so no home comparison alone keeps the live dir out.
/// What: [`SandboxScope::Off`] outside a sandbox (every path admitted);
/// [`SandboxScope::Root`] under `TRUSTY_SANDBOX=1`, admitting only paths whose
/// physical location is inside the sandbox dir; [`SandboxScope::Unresolved`]
/// when the flag is set but the dir cannot be determined, which admits nothing
/// (Fail-Open Check).
/// Test: `a_sandbox_scope_admits_only_paths_inside_the_sandbox_13351`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SandboxScope {
    /// No sandbox flag: every path is admitted, as before #13351.
    #[default]
    Off,
    /// The sandbox dir (`<dir>` of `scripts/sandbox_daemon.sh`).
    Root(PathBuf),
    /// The flag is set and the dir cannot be determined; the reason.
    Unresolved(String),
}

impl SandboxScope {
    /// Whether a write to `path` stays inside the sandbox (#13351).
    ///
    /// What: `Off` → `true`; `Unresolved` → `false`; `Root` → `true` only when
    /// `path` is absolute, has no `..` component, and its physical location
    /// (the deepest existing ancestor canonicalized, the rest appended) starts
    /// with the canonical root, so a symlink inside the sandbox that leads out
    /// is not admitted. A path or root [`physical`] cannot place, a dangling
    /// link or a link loop among them, is not admitted (Fail-Open Check).
    /// Test: `a_sandbox_scope_admits_only_paths_inside_the_sandbox_13351`,
    /// `a_dangling_link_in_the_sandbox_is_never_admitted_13351`.
    pub fn admits(&self, path: &Path) -> bool {
        match self {
            Self::Off => true,
            Self::Unresolved(_) => false,
            Self::Root(root) => {
                if !path.is_absolute()
                    || path
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return false;
                }
                match (physical(root), physical(path)) {
                    (Some(root), Some(path)) => path.starts_with(root),
                    _ => false,
                }
            }
        }
    }

    /// The home a launch writes under: `process_home` when `Off`,
    /// `<root>/home` when `Root` admits it, the reason when `Unresolved` (#13351).
    ///
    /// Why: #13351 — the TUI `/launch` and `tm validate --repair` took the
    /// process home in a sandbox and deployed into the live claude-config.
    /// What: the mapping [`resolve_launch_home`] (and so
    /// [`sandbox_launch_home`]) applies, for a scope a caller already holds.
    /// `Root` answers only once every place a launch writes under that home was
    /// checked ([`Self::check_home_writes`]), so a caller that asks first
    /// refuses before any write. Each error is complete: an unknown sandbox
    /// dir, or the path that leads out.
    /// Test: `sandboxed_launch_home_is_the_sandbox_home_not_the_process_home`,
    /// `a_sandbox_home_that_leads_out_is_refused_13351`,
    /// `a_home_write_that_would_leave_the_sandbox_is_refused_13351`,
    /// `a_sandboxed_launch_deploys_nothing_under_the_real_home_13351`.
    pub fn launch_home(&self, process_home: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
        match self {
            Self::Off => Ok(process_home),
            Self::Root(root) => {
                let home = root.join("home");
                self.check_home_writes(&home)?;
                Ok(Some(home))
            }
            Self::Unresolved(why) => Err(format!("the sandbox dir is unknown ({why})")),
        }
    }

    /// Whether every place a launch writes under `home` stays in the sandbox
    /// (#13351).
    ///
    /// Why: the config base is not `home` itself: `TRUSTY_MPM_CONFIG_DIR` or
    /// `<home>/.trusty-tools/install.toml` can name a dir outside the sandbox,
    /// and a link below either can lead out.
    /// What: resolves the base as the writers do and checks it, the config
    /// trees and `.claude`, their direct children, and every link in the
    /// agent, skill and output-style trees prep deploys. A base beside `home`
    /// but inside the sandbox dir passes. `Err` names the first path that
    /// leads out; a broken `install.toml` or an unreadable dir is `Err` too.
    /// Test: `a_home_write_that_would_leave_the_sandbox_is_refused_13351`,
    /// `a_sandbox_config_dir_beside_home_is_allowed_13351`.
    fn check_home_writes(&self, home: &Path) -> Result<(), String> {
        self.check(home)?;
        let base = crate::core::config_base::try_config_base_under(home)
            .map_err(|err| format!("the sandbox config dir cannot be resolved: {err}"))?;
        self.check(&base)?;
        let fw = crate::core::paths::FrameworkPaths::under_split(&base, home);
        let claude = home.join(".claude");
        let config = fw.managed_claude_config_dir();
        self.check(&home.join(".claude.json"))?;
        for dir in [
            &fw.root,
            &fw.root.join(crate::core::architect_launch::ARCHITECT_DIR),
            &fw.crate_config_root(),
            &config,
            &claude,
        ] {
            self.check_tree(dir, false)?;
        }
        for dir in [
            &fw.framework,
            &fw.user_skills,
            &fw.agent_deploy,
            &fw.skill_deploy_dir(),
            &config.join("output-styles"),
            &fw.claude_agents,
            &fw.claude_skills,
            &claude.join("output-styles"),
        ] {
            self.check_tree(dir, true)?;
        }
        Ok(())
    }

    /// `Err` naming `path` when this scope does not admit it (#13351).
    fn check(&self, path: &Path) -> Result<(), String> {
        if self.admits(path) {
            return Ok(());
        }
        Err(format!(
            "{} leads out of the sandbox dir (#13351)",
            path.display()
        ))
    }

    /// [`Self::check`] on `dir` and each link in it, below it too when `deep`.
    /// A missing `dir` passes; one that cannot be read is an error.
    fn check_tree(&self, dir: &Path, deep: bool) -> Result<(), String> {
        self.check(dir)?;
        let unreadable =
            |err: std::io::Error| format!("{} cannot be checked: {err}", dir.display());
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(unreadable(err)),
        };
        for entry in entries {
            let entry = entry.map_err(unreadable)?;
            let kind = entry.file_type().map_err(unreadable)?;
            if kind.is_symlink() {
                self.check(&entry.path())?;
            } else if deep && kind.is_dir() {
                self.check_tree(&entry.path(), true)?;
            }
        }
        Ok(())
    }

    /// The sandbox-owned Claude config dir: `<root>/home/.trusty-tools/trusty-mpm/claude-config`;
    /// `None` unless [`SandboxScope::Root`] (#13351).
    ///
    /// `scripts/sandbox_daemon.sh` prints this dir as the client's
    /// `CLAUDE_CONFIG_DIR` only when no `install.toml` `config_dir` is set; with
    /// one it prints `<config_dir>/.trusty-tools/trusty-mpm/claude-config`,
    /// which is also inside the sandbox, so [`Self::admits`] keeps it.
    pub fn claude_config_dir(&self) -> Option<PathBuf> {
        match self {
            Self::Root(root) => Some(
                crate::core::trusty_tools_config::managed_claude_config_dir_at(&root.join("home")),
            ),
            _ => None,
        }
    }
}

/// `path` with its deepest existing ancestor canonicalized (#13351).
///
/// What: only a component `symlink_metadata` reports as not found counts as
/// missing. One that exists and does not canonicalize (a dangling link, a link
/// loop, an unreadable dir) is `None`: a later write could follow it anywhere.
/// Test: `a_dangling_link_in_the_sandbox_is_never_admitted_13351`.
fn physical(path: &Path) -> Option<PathBuf> {
    // A trailing `/` makes `symlink_metadata` follow the link; `components` drops it.
    let path: PathBuf = path.components().collect();
    let mut rest = Vec::new();
    let mut cur = path.as_path();
    loop {
        if let Ok(real) = std::fs::canonicalize(cur) {
            return Some(rest.iter().rev().fold(real, |acc, part| acc.join(part)));
        }
        match std::fs::symlink_metadata(cur) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return None,
        }
        rest.push(cur.file_name()?);
        cur = cur.parent()?;
    }
}

/// [`SandboxScope`] from the env passed in (#13351).
///
/// What: [`SandboxScope::Off`] without `TRUSTY_SANDBOX=1`; the sandbox dir
/// [`resolve_launch_home`] uses; [`SandboxScope::Unresolved`] when that refuses.
/// Test: `a_sandbox_scope_admits_only_paths_inside_the_sandbox_13351`.
pub fn sandbox_scope_in(
    sandbox: Option<&std::ffi::OsStr>,
    data_override: Option<&std::ffi::OsStr>,
) -> SandboxScope {
    match sandbox_root_in(sandbox, data_override) {
        Ok(None) => SandboxScope::Off,
        Ok(Some(root)) => SandboxScope::Root(root),
        Err(why) => SandboxScope::Unresolved(why),
    }
}

/// [`sandbox_scope_in`] over this process's env (#13351).
pub fn sandbox_scope() -> SandboxScope {
    sandbox_scope_in(
        std::env::var_os("TRUSTY_SANDBOX").as_deref(),
        std::env::var_os(trusty_common::DATA_DIR_OVERRIDE_ENV).as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    /// #13351: under the flag only paths inside the sandbox dir are admitted;
    /// an unresolved sandbox admits nothing; no flag admits everything.
    #[test]
    fn a_sandbox_scope_admits_only_paths_inside_the_sandbox_13351() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        let sbx = base.join("sbx");
        let live = base.join("live").join("claude-config");
        std::fs::create_dir_all(sbx.join("home")).expect("mkdir");
        std::fs::create_dir_all(&live).expect("mkdir");
        let data = sbx.join("data");
        let scope = sandbox_scope_in(Some(OsStr::new("1")), Some(data.as_os_str()));
        assert_eq!(scope, SandboxScope::Root(sbx.clone()));
        assert!(scope.admits(&sbx.join("home/.claude/settings.json")));
        assert!(!scope.admits(&live.join("settings.json")));
        assert!(!scope.admits(&sbx.join("home/../../live/claude-config")));
        #[cfg(unix)]
        {
            let link = sbx.join("home").join("cfg");
            std::os::unix::fs::symlink(&live, &link).expect("symlink");
            assert!(!scope.admits(&link.join("settings.json")));
        }
        assert_eq!(
            scope.claude_config_dir(),
            Some(sbx.join("home/.trusty-tools/trusty-mpm/claude-config"))
        );
        let unresolved = sandbox_scope_in(Some(OsStr::new("1")), None);
        assert!(matches!(unresolved, SandboxScope::Unresolved(_)));
        assert!(!unresolved.admits(&sbx.join("home")));
        let off = sandbox_scope_in(None, Some(data.as_os_str()));
        assert_eq!(off, SandboxScope::Off);
        assert!(off.admits(&live));
    }

    /// #13351: a `<sandbox>/home` that leads out of the sandbox, or that
    /// dangles, is refused; a missing plain one is the sandbox home.
    ///
    /// Red before the fix: `launch_home` answered `<root>/home` unchecked, so
    /// a write through it followed the link out.
    #[cfg(unix)]
    #[test]
    fn a_sandbox_home_that_leads_out_is_refused_13351() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        let live = base.join("live");
        std::fs::create_dir_all(&live).expect("mkdir");
        for (name, target) in [("out", live.clone()), ("dangling", base.join("missing"))] {
            let root = base.join(name);
            std::fs::create_dir_all(&root).expect("mkdir");
            symlink(target, root.join("home")).expect("symlink");
            let got = SandboxScope::Root(root).launch_home(Some(live.clone()));
            assert!(got.is_err(), "{name}: admitted {got:?}");
        }
        let fresh = base.join("fresh");
        let got = SandboxScope::Root(fresh.clone()).launch_home(Some(live));
        assert_eq!(got, Ok(Some(fresh.join("home"))));
    }

    /// #13351: a home write that would land outside the sandbox is refused
    /// whichever step leads out: `install.toml`, a config tree, or a dir or
    /// file below one. The refusal names the path.
    ///
    /// Red before the fix: only `<root>/home` itself was checked.
    #[cfg(unix)]
    #[test]
    fn a_home_write_that_would_leave_the_sandbox_is_refused_13351() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        let live = base.join("live");
        std::fs::create_dir_all(&live).expect("mkdir");
        let framework = crate::core::paths::FRAMEWORK_DIR_NAME;
        let config = ".trusty-tools/trusty-mpm"; // path-literal: allow (#13351 test names the layout)
        let mut admitted = Vec::new();
        for (n, link) in [
            framework.to_owned(),
            format!("{framework}/architect-launch/launch-grants"),
            format!("{framework}/framework/skills/tm-doctor"),
            format!("{config}/launch-specs"),
            format!("{config}/session-settings"),
            format!("{config}/claude-config/agents"),
            format!("{config}/claude-config/skills/tm-doctor/refs"),
            ".claude".to_owned(),
            ".claude/output-styles/tm.md".to_owned(),
            ".claude.json".to_owned(),
        ]
        .into_iter()
        .enumerate()
        {
            let root = base.join(format!("sbx-{n}"));
            let link = root.join("home").join(link);
            std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
            symlink(&live, &link).expect("symlink");
            match SandboxScope::Root(root).launch_home(None) {
                Err(why) if why.contains(&link.display().to_string()) => {}
                got => admitted.push((link, got)),
            }
        }
        assert!(admitted.is_empty(), "not refused by name: {admitted:#?}");

        // A link that stays inside, and a broken `install.toml`.
        let root = base.join("inside");
        let skills = root.join("home").join(framework).join("skills");
        std::fs::create_dir_all(root.join("mine")).expect("mkdir");
        std::fs::create_dir_all(&skills).expect("mkdir");
        symlink(root.join("mine"), skills.join("mine")).expect("symlink");
        let scope = SandboxScope::Root(root.clone());
        assert_eq!(scope.launch_home(None), Ok(Some(root.join("home"))));
        let tools = root
            .join("home")
            .join(trusty_common::install_paths::TOOLS_DIR_NAME);
        std::fs::create_dir_all(&tools).expect("mkdir");
        std::fs::write(tools.join("install.toml"), "config_dir = 7\n").expect("write");
        assert!(scope.launch_home(None).is_err(), "a broken install.toml");
    }

    /// #13351: a link whose target does not exist (yet) names a place the check
    /// cannot prove is inside the sandbox, so nothing through it is admitted.
    ///
    /// Red before the fix: `physical` read a dangling link as a missing plain
    /// path and placed it, by name, inside the sandbox.
    #[cfg(unix)]
    #[test]
    fn a_dangling_link_in_the_sandbox_is_never_admitted_13351() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        let (sbx, live) = (base.join("sbx"), base.join("live"));
        let home = sbx.join("home");
        std::fs::create_dir_all(home.join("real")).expect("mkdir");
        std::fs::create_dir_all(&live).expect("mkdir");
        for (target, name) in [
            (live.join("missing"), "gone"),
            (live.join("no/such/dir"), "deep"),
            (home.join("gone"), "chain"),
            (PathBuf::from("../../live/missing"), "relative"),
            (home.join("loop-b"), "loop-a"),
            (home.join("loop-a"), "loop-b"),
            (home.join("absent"), "inner"),
            (home.join("real"), "resolved"),
        ] {
            symlink(target, home.join(name)).expect("symlink");
        }
        let scope = SandboxScope::Root(sbx.clone());
        let mut admitted = Vec::new();
        for name in ["gone", "deep", "chain", "relative", "loop-a", "inner"] {
            let link = home.join(name);
            // The link, the link with a trailing `/`, and paths below it.
            for path in [
                link.clone(),
                link.join(""),
                link.join("settings.json"),
                link.join("a/b"),
            ] {
                if scope.admits(&path) {
                    admitted.push(path);
                }
            }
        }
        assert!(admitted.is_empty(), "admitted: {admitted:#?}");
        // A sandbox root that is itself a dangling link admits nothing.
        let root_link = base.join("root-link");
        symlink(base.join("nowhere"), &root_link).expect("symlink");
        assert!(!SandboxScope::Root(root_link.clone()).admits(&root_link.join("home")));
        // Plain missing paths, a link that resolves inside, and a root not
        // created yet are still admitted.
        assert!(scope.admits(&home.join("new/dir/settings.json")));
        assert!(scope.admits(&home.join("resolved/settings.json")));
        let new_root = base.join("new-root");
        assert!(SandboxScope::Root(new_root.clone()).admits(&new_root.join("home")));
    }
}
