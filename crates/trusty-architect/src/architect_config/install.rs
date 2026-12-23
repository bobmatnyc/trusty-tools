//! The install-path defaults of `architect_config.py` (#12433, bundled #11821 P6b).
//!
//! Why: the bundled script takes the `projects_root` and `claude_config_dir`
//! defaults from the install's own paths, so a relocated install
//! (`TRUSTY_MPM_CONFIG_DIR`, `TRUSTY_MPM_WORKSPACE_ROOT`, `install.toml`)
//! moves them; the frozen copy hard-coded `~/...` paths.
//! What: [`install_projects_root`] and [`managed_claude_config_dir`] run
//! [`crate::install_paths`]' one-key chain (env, then `<home>/.trusty-tools/
//! install.toml`, then the default) and turn its errors into the script's
//! [`ConfigError`] texts. `home` is `HOME`, else the process's home dir, as
//! `_home` falls back to `expanduser("~")`.
//! Departure (#12433): a TOML syntax error, an undecodable file, or a
//! non-string value reads `<path>: not valid install TOML (<detail>)` with the
//! local reader's detail text, where the script prints `tomllib`'s wording or,
//! for a non-string value, `<path>: <key>: must be a string path`.
//! Test: `install_paths_follow_the_bundled_chain`,
//! `install_path_errors_use_the_script_texts`, and the
//! `tests/fixtures/replay/architect_config_bundled` recordings.

use std::path::{Path, PathBuf};

use super::{ConfigError, Env, fail, set};
use crate::install_paths::{
    self, CONFIG_DIR_ENV, InstallPathsError, PROJECTS_ROOT_ENV, PathSource, install_file_path,
};

/// `INSTALL_KEYS`, in the script's order (its unknown-key message lists them).
const INSTALL_KEYS: &str = "['projects_root', 'config_dir', 'claude_config_dir', 'codex_home']";

/// `_home(env)`: `HOME` when set and non-empty, else the process's home dir.
fn home(env: Env<'_>) -> Result<PathBuf, ConfigError> {
    set(env, "HOME")
        .map(PathBuf::from)
        .or_else(std::env::home_dir)
        .ok_or_else(|| ConfigError("HOME is unset and no home directory is known".into()))
}

/// One [`InstallPathsError`] as the script's `ConfigError` text.
fn script_error(e: InstallPathsError, home: &Path, env_var: &str) -> ConfigError {
    let file = install_file_path(home).to_string_lossy().into_owned();
    let origin = |o: PathSource| match o {
        PathSource::Env => env_var.to_owned(),
        _ => file.clone(),
    };
    match e {
        InstallPathsError::Empty { key, origin: o }
        | InstallPathsError::Relative { key, origin: o, .. } => {
            fail(&origin(o), key, "a non-empty absolute path")
        }
        InstallPathsError::Read { source, .. }
            if source.kind() == std::io::ErrorKind::InvalidData =>
        {
            ConfigError(format!("{file}: not valid install TOML ({source})"))
        }
        InstallPathsError::Read { source, .. } => ConfigError(format!(
            "{file}: cannot read: {}",
            crate::writers::os_class(&source)
        )),
        InstallPathsError::Parse { message, .. } => {
            let unknown = message
                .strip_prefix("unknown key `")
                .and_then(|r| r.split_once('`'))
                .map(|(k, _)| k.to_owned());
            match unknown {
                Some(k) => fail(&file, &k, &format!("one of {INSTALL_KEYS} (unknown field)")),
                // #12433: departure: the local reader's detail, not tomllib's.
                None => ConfigError(format!("{file}: not valid install TOML ({message})")),
            }
        }
    }
}

/// `install_config_dir(environ)`: `TRUSTY_MPM_CONFIG_DIR`, install.toml `config_dir`, else home.
pub(super) fn install_config_dir(env: Env<'_>) -> Result<PathBuf, ConfigError> {
    let home = home(env)?;
    install_paths::config_dir(&home, env)
        .map(|r| r.path)
        .map_err(|e| script_error(e, &home, CONFIG_DIR_ENV))
}

/// `install_projects_root(environ)`: `TRUSTY_MPM_WORKSPACE_ROOT`, install.toml, else `<home>/trusty-mpm-projects`.
pub(super) fn install_projects_root(env: Env<'_>) -> Result<String, ConfigError> {
    let home = home(env)?;
    // #12433: the script has no template rung.
    install_paths::projects_root(&home, env, None)
        .map(|r| r.path.to_string_lossy().into_owned())
        .map_err(|e| script_error(e, &home, PROJECTS_ROOT_ENV))
}

/// `managed_claude_config_dir(environ)`: `<config_dir>/.trusty-tools/trusty-mpm/claude-config`.
pub(super) fn managed_claude_config_dir(env: Env<'_>) -> Result<String, ConfigError> {
    let dir = install_config_dir(env)?
        .join(".trusty-tools")
        .join("trusty-mpm")
        .join("claude-config");
    Ok(dir.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
        move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
    }

    #[test]
    fn install_paths_follow_the_bundled_chain() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let h = tmp.path().to_string_lossy().into_owned();
        let plain = lookup(vec![("HOME", h.clone())]);
        assert_eq!(
            managed_claude_config_dir(&plain).expect("dir"),
            format!("{h}/.trusty-tools/trusty-mpm/claude-config")
        );
        assert_eq!(
            install_projects_root(&plain).expect("root"),
            format!("{h}/trusty-mpm-projects")
        );
        let moved = lookup(vec![
            ("HOME", h.clone()),
            (CONFIG_DIR_ENV, " ~/cfg ".into()),
            (PROJECTS_ROOT_ENV, "/srv/work".into()),
        ]);
        assert_eq!(
            managed_claude_config_dir(&moved).expect("dir"),
            format!("{h}/cfg/.trusty-tools/trusty-mpm/claude-config")
        );
        assert_eq!(install_projects_root(&moved).expect("root"), "/srv/work");
        std::fs::create_dir_all(tmp.path().join(".trusty-tools")).expect("mkdir");
        std::fs::write(
            tmp.path().join(".trusty-tools/install.toml"),
            "config_dir = \"/opt/cfg\"\n",
        )
        .expect("write");
        assert_eq!(
            managed_claude_config_dir(&plain).expect("dir"),
            "/opt/cfg/.trusty-tools/trusty-mpm/claude-config"
        );
    }

    #[test]
    fn install_path_errors_use_the_script_texts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let h = tmp.path().to_string_lossy().into_owned();
        let rel = lookup(vec![("HOME", h.clone()), (CONFIG_DIR_ENV, "rel".into())]);
        assert_eq!(
            install_config_dir(&rel).map_err(|e| e.0),
            Err("TRUSTY_MPM_CONFIG_DIR: config_dir: must be a non-empty absolute path".into())
        );
        let plain = lookup(vec![("HOME", h.clone())]);
        let file = format!("{h}/.trusty-tools/install.toml");
        std::fs::create_dir_all(tmp.path().join(".trusty-tools")).expect("mkdir");
        std::fs::write(&file, "projects_root = \"rel\"\n").expect("write");
        assert_eq!(
            install_projects_root(&plain).map_err(|e| e.0),
            Err(format!(
                "{file}: projects_root: must be a non-empty absolute path"
            ))
        );
        std::fs::write(&file, "bogus = \"/x\"\n").expect("write");
        assert_eq!(
            install_projects_root(&plain).map_err(|e| e.0),
            Err(format!(
                "{file}: bogus: must be one of {INSTALL_KEYS} (unknown field)"
            ))
        );
        std::fs::write(&file, "projects_root = \n").expect("write");
        let e = install_projects_root(&plain).expect_err("broken");
        assert!(
            e.0.starts_with(&format!("{file}: not valid install TOML (")),
            "{}",
            e.0
        );
    }
}
