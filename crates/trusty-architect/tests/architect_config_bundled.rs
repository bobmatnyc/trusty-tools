//! #12433: `architect_config` follows the bundled `python/trusty-architect/scripts` copy.
//!
//! The frozen port listed `schema_version` as unknown, defaulted
//! `projects_root` and `claude_config_dir` to fixed `~/...` paths, and had no
//! `poll-interval|owner-name` command line. Every fixture is synthetic.

use std::path::Path;

use trusty_architect::architect_config::load;

fn env_of(pairs: Vec<(&'static str, String)>) -> impl Fn(&str) -> Option<String> {
    move |k: &str| pairs.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone())
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, text).expect("write");
}

/// Why: a seeded `local/architect.json` carries `schema_version` (bundled #11002); it is not a stray key.
/// What: a file with `schema_version` loads with an empty `unknown`.
/// Test: this test.
#[test]
fn schema_version_is_a_known_key() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let h = tmp.path().to_string_lossy().into_owned();
    write(
        tmp.path(),
        "local/architect.json",
        "{\"schema_version\": 1}\n",
    );
    let c = load(tmp.path(), &env_of(vec![("HOME", h)])).expect("load");
    assert_eq!(c.unknown, Vec::<String>::new());
}

/// Why: a relocated install moves the defaults (bundled #11821 P6b).
/// What: with neither env nor the file deciding, `TRUSTY_MPM_WORKSPACE_ROOT`
/// is the projects root and `TRUSTY_MPM_CONFIG_DIR` holds the claude-config
/// dir; with no overrides they sit under `HOME`.
/// Test: this test.
#[test]
fn install_paths_set_the_defaults() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let h = tmp.path().to_string_lossy().into_owned();
    let plain = load(tmp.path(), &env_of(vec![("HOME", h.clone())])).expect("load");
    assert_eq!(plain.projects_root, format!("{h}/trusty-mpm-projects"));
    assert_eq!(
        plain.claude_config_dir,
        format!("{h}/.trusty-tools/trusty-mpm/claude-config")
    );
    let moved = env_of(vec![
        ("HOME", h.clone()),
        ("TRUSTY_MPM_WORKSPACE_ROOT", "/srv/work".into()),
        ("TRUSTY_MPM_CONFIG_DIR", "/opt/cfg".into()),
    ]);
    let c = load(tmp.path(), &moved).expect("load");
    assert_eq!(c.projects_root, "/srv/work");
    assert_eq!(
        c.claude_config_dir,
        "/opt/cfg/.trusty-tools/trusty-mpm/claude-config"
    );
}

/// Why: a broken install file must fail the load, never fall back to `HOME`,
/// yet must not block a value env or the file already decided.
/// What: an unknown key in `install.toml` fails the load with the script's
/// text; with `ARCHITECT_PROJECTS_ROOT` and `CLAUDE_CONFIG_DIR` set it loads.
/// Test: this test.
#[test]
fn a_broken_install_file_fails_unless_env_or_the_file_decides() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let h = tmp.path().to_string_lossy().into_owned();
    write(tmp.path(), ".trusty-tools/install.toml", "bogus = \"/x\"\n");
    let e = load(tmp.path(), &env_of(vec![("HOME", h.clone())])).expect_err("broken");
    assert_eq!(
        e.0,
        format!(
            "{h}/.trusty-tools/install.toml: bogus: must be one of ['projects_root', 'config_dir', 'claude_config_dir', 'codex_home'] (unknown field)"
        )
    );
    let decided = env_of(vec![
        ("HOME", h.clone()),
        ("ARCHITECT_PROJECTS_ROOT", "/p".into()),
        ("CLAUDE_CONFIG_DIR", "/c".into()),
    ]);
    let c = load(tmp.path(), &decided).expect("env decides");
    assert_eq!(
        (c.projects_root.as_str(), c.claude_config_dir.as_str()),
        ("/p", "/c")
    );
}

/// Why: the shipped binary must route `architect-config` to the port of the script's command line.
/// What: `trusty-architect-session architect-config poll-interval` in a
/// checkout prints the configured cadence; a wrong name is exit 2.
/// Test: this test.
#[test]
fn the_binary_prints_the_poll_interval() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonical");
    write(&root, "ARCHITECT.md", "# Architect\n");
    write(&root, "local/architect.json", "{\"poll_interval_s\": 90}\n");
    let run = |arg: &str| {
        std::process::Command::new(env!("CARGO_BIN_EXE_trusty-architect-session"))
            .env_clear()
            .env("HOME", &root)
            .env("PATH", "/usr/bin:/bin")
            .current_dir(&root)
            .args(["architect-config", arg])
            .output()
            .expect("run")
    };
    let out = run("poll-interval");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "90\n");
    assert_eq!(out.status.code(), Some(0));
    let out = run("nope");
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "usage: architect-config poll-interval|owner-name\n"
    );
    assert_eq!(out.status.code(), Some(2));
}
