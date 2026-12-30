//! The user-tier Claude config a launch writes into (#9846).
//!
//! Why: with `CLAUDE_CONFIG_DIR` set, Claude Code reads its user tier from that
//! directory — `settings.json` and `.claude.json` both (see
//! `managed_config::prepare_interactive_config_dir`, which seeds trust into
//! `<config_dir>/.claude.json` for the same reason). The launch pipeline joined
//! both files onto the home instead, so `tm validate --repair` wrote a
//! statusLine and a trust seed no session reads, and never stripped legacy hooks
//! from the file sessions do read. One resolver keeps the statusLine seed, the
//! trust seed and the legacy-hook strip on one directory, and that directory is
//! the one `tm doctor` reads (`session_record::claude_config_dir_override`).
//! What: [`resolve`] (pure) and [`resolve_for_write`] (declines an unusable
//! location), both over a caller-supplied home and config dir.
//! Test: `user_tier_follows_the_config_dir_when_one_is_named`,
//! `repair_writes_the_user_tier_under_claude_config_dir`.

use std::path::{Path, PathBuf};

use crate::core::launch_home::SandboxScope;

/// Where the user-tier Claude config lives for one launch.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct UserTier {
    /// The directory holding `settings.json`: the config dir, else `<home>/.claude`.
    pub(super) dir: PathBuf,
    /// The trust/onboarding file: `<config_dir>/.claude.json`, else `<home>/.claude.json`.
    pub(super) claude_json: PathBuf,
}

impl UserTier {
    /// The user-tier `settings.json`.
    pub(super) fn settings_json(&self) -> PathBuf {
        self.dir.join("settings.json")
    }
}

/// The user tier for `home`, relocated to `config_dir` when one is named.
///
/// Why: see the module doc. `config_dir` is an argument, never an env read, so
/// a test names it without a process-global `CLAUDE_CONFIG_DIR` write.
/// What: `config_dir` holds both files when `Some`; otherwise `<home>/.claude`
/// and `<home>/.claude.json`, the pre-#9846 layout. `None` when neither is given.
/// Test: `user_tier_follows_the_config_dir_when_one_is_named`.
pub(super) fn resolve(home: Option<&Path>, config_dir: Option<&Path>) -> Option<UserTier> {
    match config_dir {
        Some(dir) => Some(UserTier {
            dir: dir.to_path_buf(),
            claude_json: dir.join(".claude.json"),
        }),
        None => home.map(|home| UserTier {
            dir: crate::core::session_record::default_claude_config_dir_under(home),
            claude_json: home.join(".claude.json"),
        }),
    }
}

/// The user tier's config dir for a caller whose home a test may pin (#9999).
///
/// Why: the daemon and the connect client take their home from a test pin
/// when one is set (#8545). `CLAUDE_CONFIG_DIR` is set inside every managed
/// session, so reading it under a pinned home would send a test's user-tier
/// writes into the operator's real config dir.
/// What: `pinned_config_dir` when `pinned_home` is `Some`; otherwise
/// [`crate::core::session_record::claude_config_dir_override`], the dir #9846
/// resolves for `tm validate --repair`. Feed the answer to [`resolve_for_write`].
/// Test: `a_pinned_home_never_reads_the_ambient_config_dir`.
pub fn user_tier_config_dir(
    pinned_home: Option<&Path>,
    pinned_config_dir: Option<&Path>,
) -> Option<PathBuf> {
    match pinned_home {
        Some(_) => pinned_config_dir.map(Path::to_path_buf),
        None => crate::core::session_record::claude_config_dir_override(),
    }
}

/// The user tier's config dir for a CLI launch under `home` (#10025).
///
/// Why: a CLI launch names its home, and production names the process home.
/// `CLAUDE_CONFIG_DIR` belongs to that home only, so a sandbox or test home
/// must never read it, the case [`user_tier_config_dir`] guards for the daemon.
/// What: [`user_tier_config_dir`], with `home` pinned when it is not
/// `dirs::home_dir()`; the process home (or none) reads `CLAUDE_CONFIG_DIR`.
/// #13351: `Err` when this process runs in a sandbox whose dir is unknown.
/// Test: `a_cli_home_reads_the_config_dir_only_as_the_process_home_10025`.
pub(super) fn config_dir_for_home(home: Option<&Path>) -> Result<Option<PathBuf>, String> {
    // #13351: the sandbox, when this process runs in one, bounds the answer.
    config_dir_for_home_scoped(home, &crate::core::launch_home::sandbox_scope())
}

/// [`config_dir_for_home`] with the sandbox scope passed in (#13351).
///
/// What: the process home and `CLAUDE_CONFIG_DIR` through
/// [`config_dir_for_home_in`] under `scope`.
/// Test: `an_unknown_sandbox_dir_refuses_isolated_prep_and_leaves_the_home_byte_identical_13351`.
pub fn config_dir_for_home_scoped(
    home: Option<&Path>,
    scope: &SandboxScope,
) -> Result<Option<PathBuf>, String> {
    let process_home = dirs::home_dir();
    let ambient = crate::core::session_record::claude_config_dir_override();
    config_dir_for_home_in(home, process_home.as_deref(), ambient, scope)
}

/// [`config_dir_for_home`] with the process home, `CLAUDE_CONFIG_DIR` and the
/// sandbox scope passed in.
///
/// Why (#10025): `tm session start` resolves a sandbox home in the binary, and
/// a test must name the "real" config dir without a process-global env write.
/// #13351: a sandboxed client run with `HOME=<sandbox>/home` made `home` equal
/// `process_home`, so the caller's live `CLAUDE_CONFIG_DIR` came back and the
/// #12077 migration rewrote the operator's `claude-config/settings.json`.
/// What: outside a sandbox ([`SandboxScope::Off`]), `None` when `home` is
/// `Some` and not `process_home`, otherwise `ambient`. In a sandbox
/// ([`SandboxScope::Root`]): `ambient` only when the sandbox admits it; else
/// `None` when `home` is inside the sandbox (the user tier is then
/// `<home>/.claude`), else the sandbox-owned config dir, or `Err` when the
/// sandbox does not admit that one either (a link leads out). An unresolved sandbox
/// is `Err`: `None` would fall back to `<home>/.claude` and `<home>/.claude.json`,
/// so every caller refuses before it writes (Fail-Open Check). Never the live
/// dir in a sandbox.
/// Test: `a_sandboxed_session_start_writes_nothing_to_the_real_config_dir_10025`,
/// `a_sandboxed_session_start_with_the_sandbox_home_leaves_the_live_config_byte_identical_13351`,
/// `a_sandboxed_config_dir_is_never_the_live_one_13351`,
/// `a_sandboxed_config_dir_is_never_a_dangling_link_13351`.
pub fn config_dir_for_home_in(
    home: Option<&Path>,
    process_home: Option<&Path>,
    ambient: Option<PathBuf>,
    scope: &SandboxScope,
) -> Result<Option<PathBuf>, String> {
    match scope {
        SandboxScope::Off => Ok(match home {
            Some(home) if process_home != Some(home) => None,
            _ => ambient,
        }),
        // #13351: the sandbox value wins over the caller's env and home.
        SandboxScope::Root(root) => match ambient.filter(|dir| scope.admits(dir)) {
            Some(dir) => Ok(Some(dir)),
            None if home.is_some_and(|home| scope.admits(home)) => Ok(None),
            // #13351: the fallback is held to the same check, never assumed inside.
            None => match scope.claude_config_dir().filter(|dir| scope.admits(dir)) {
                Some(dir) => Ok(Some(dir)),
                None => Err(format!(
                    "refusing a user-tier write: the config dir under the sandbox {} does not \
                     resolve inside it",
                    root.display()
                )),
            },
        },
        // #13351: refuse, never fall back to a home or the caller's env.
        SandboxScope::Unresolved(why) => Err(format!(
            "refusing a user-tier write: TRUSTY_SANDBOX=1 but the sandbox dir is unknown ({why})"
        )),
    }
}

/// [`resolve`], declined unless the location is absolute.
///
/// Why (#5544): a relative or absent base would send a user-global write beside
/// the process's working directory. Declining is correct: both callers are
/// best-effort side effects.
/// What: [`resolve`], logging at `warn!` and returning `None` when nothing
/// resolves or the resolved directory is relative.
/// Test: `home_writes_are_skipped_when_the_home_is_unusable`.
pub(super) fn resolve_for_write(
    home: Option<&Path>,
    config_dir: Option<&Path>,
) -> Option<UserTier> {
    match resolve(home, config_dir) {
        Some(tier) if tier.dir.is_absolute() => Some(tier),
        Some(tier) => {
            tracing::warn!(
                dir = %tier.dir.display(),
                "skipping user-global session writes: the user-tier directory is not absolute"
            );
            None
        }
        None => {
            tracing::warn!("skipping user-global session writes: no home directory resolved");
            None
        }
    }
}

/// The user-tier `settings.json` for `home` and `config_dir`, through
/// [`resolve_for_write`] (#12077).
///
/// Why: the one-time `statusLine` strip must target the file the retired
/// statusLine writer did, which resolved it exactly this way (#9846, #9999).
/// What: `<config_dir>/settings.json` when `config_dir` is named, else
/// `<home>/.claude/settings.json`; `None` when the location is unusable.
/// Test: `a_relocated_user_tier_statusline_is_removed_once_12077`.
pub fn user_settings_for_write(home: Option<&Path>, config_dir: Option<&Path>) -> Option<PathBuf> {
    resolve_for_write(home, config_dir).map(|tier| tier.settings_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #9846: a named config dir holds both files; without one the home layout
    /// is unchanged.
    #[test]
    fn user_tier_follows_the_config_dir_when_one_is_named() {
        let home = Path::new("/h");
        let cfg = Path::new("/cfg");
        assert_eq!(
            resolve(Some(home), Some(cfg)),
            Some(UserTier {
                dir: PathBuf::from("/cfg"),
                claude_json: PathBuf::from("/cfg/.claude.json"),
            })
        );
        let unset = resolve(Some(home), None).expect("a home resolves");
        assert_eq!(unset.settings_json(), Path::new("/h/.claude/settings.json"));
        assert_eq!(unset.claude_json, Path::new("/h/.claude.json"));
        assert_eq!(resolve(None, None), None);
        assert_eq!(resolve_for_write(Some(home), Some(Path::new("rel"))), None);
    }

    /// #9999: a pinned home takes only the pinned config dir, never the
    /// ambient `CLAUDE_CONFIG_DIR` this test process may carry.
    #[test]
    // #12312: reads CLAUDE_CONFIG_DIR, serialize with its writers
    #[serial_test::serial]
    fn a_pinned_home_never_reads_the_ambient_config_dir() {
        let home = Path::new("/h");
        let cfg = Path::new("/cfg");
        assert_eq!(user_tier_config_dir(Some(home), None), None);
        assert_eq!(
            user_tier_config_dir(Some(home), Some(cfg)),
            Some(PathBuf::from("/cfg"))
        );
        assert_eq!(
            user_tier_config_dir(None, Some(cfg)),
            crate::core::session_record::claude_config_dir_override()
        );
    }

    /// #13351: in a sandbox the resolved config dir is never the caller's live
    /// one, whatever the home; a config dir inside the sandbox is kept.
    #[test]
    fn a_sandboxed_config_dir_is_never_the_live_one_13351() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        let (sbx, real_home) = (base.join("sbx"), base.join("real-home"));
        let live = real_home.join(".trusty-tools/trusty-mpm/claude-config"); // path-literal: allow (#13351 test fixture mimics the live dir)
        let sbx_home = sbx.join("home");
        for dir in [&live, &sbx_home] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let scope = SandboxScope::Root(sbx.clone());
        let ours = scope.claude_config_dir().expect("a sandbox config dir");
        // HOME=<sandbox>/home: the user tier stays under the sandbox home.
        let got =
            config_dir_for_home_in(Some(&sbx_home), Some(&sbx_home), Some(live.clone()), &scope);
        assert_eq!(got, Ok(None));
        // The real home: the sandbox-owned config dir, not the live one.
        let got = config_dir_for_home_in(
            Some(&real_home),
            Some(&real_home),
            Some(live.clone()),
            &scope,
        );
        assert_eq!(got, Ok(Some(ours.clone())));
        // The dir `scripts/sandbox_daemon.sh` prints is kept.
        let got = config_dir_for_home_in(
            Some(&sbx_home),
            Some(&real_home),
            Some(ours.clone()),
            &scope,
        );
        assert_eq!(got, Ok(Some(ours)));
        // An unknown sandbox dir refuses; `None` would mean `<home>/.claude`.
        let unresolved = SandboxScope::Unresolved("no data dir".to_owned());
        let got =
            config_dir_for_home_in(Some(&real_home), Some(&real_home), Some(live), &unresolved);
        assert!(got.is_err(), "{got:?}");
    }

    /// #13351: a `CLAUDE_CONFIG_DIR` that is a dangling link in the sandbox is
    /// dropped, and a sandbox home that is one refuses; neither is a write base.
    #[cfg(unix)]
    #[test]
    fn a_sandboxed_config_dir_is_never_a_dangling_link_13351() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        let (sbx, real_home) = (base.join("sbx"), base.join("real-home"));
        let sbx_home = sbx.join("home");
        for dir in [&sbx_home, &real_home] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let link = sbx_home.join("cfg");
        symlink(real_home.join("not-yet"), &link).expect("symlink");
        let scope = SandboxScope::Root(sbx);
        let got = config_dir_for_home_in(Some(&sbx_home), Some(&sbx_home), Some(link), &scope);
        assert_eq!(got, Ok(None));
        // `<sandbox>/home` itself dangling: no dir under it is a safe answer.
        let other = base.join("other");
        std::fs::create_dir_all(&other).expect("mkdir");
        symlink(real_home.join("not-yet"), other.join("home")).expect("symlink");
        let scope = SandboxScope::Root(other);
        let got = config_dir_for_home_in(Some(&real_home), Some(&real_home), None, &scope);
        assert!(got.is_err(), "{got:?}");
    }

    /// #10025: a sandbox or test home never reads the ambient
    /// `CLAUDE_CONFIG_DIR`; the process home reads it, as the daemon does.
    #[test]
    #[serial_test::serial]
    fn a_cli_home_reads_the_config_dir_only_as_the_process_home_10025() {
        let temp = tempfile::tempdir().expect("tempdir");
        let off = SandboxScope::Off;
        let at = |home: Option<&Path>| config_dir_for_home_scoped(home, &off).expect("no sandbox");
        assert_eq!(at(Some(temp.path())), None);
        let ambient = crate::core::session_record::claude_config_dir_override();
        assert_eq!(at(dirs::home_dir().as_deref()), ambient);
        assert_eq!(at(None), ambient);
    }
}
