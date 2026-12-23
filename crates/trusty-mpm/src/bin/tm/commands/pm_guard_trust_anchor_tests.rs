//! Unit tests for the #8878 trust-anchor floor (`pm_guard_trust_anchor.rs`).

use super::*;
use serde_json::json;
use trusty_mpm::core::session_profile::ArchitectConfig;

/// A scratch home holding the config anchor, and a working directory.
pub(crate) struct Fixture {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) home: PathBuf,
    pub(crate) cwd: PathBuf,
    pub(crate) anchor: PathBuf,
    pub(crate) project: PathBuf,
}

pub(crate) fn fixture() -> Fixture {
    let dir = tempfile::tempdir_in(fixture_base()).expect("tempdir");
    let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
    let home = root.join("home");
    std::fs::create_dir_all(home.join(ANCHOR_ROOT)).expect("mkdir anchor root");
    let anchor = home.join(ANCHOR_ROOT).join(CONFIG_ANCHOR);
    std::fs::write(&anchor, "[supervisor]\n").expect("write anchor");
    let cwd = root.join("work");
    std::fs::create_dir_all(&cwd).expect("mkdir work");
    std::fs::write(cwd.join("a.txt"), "a\n").expect("write a.txt");
    std::fs::write(cwd.join(CONFIG_ANCHOR), "copy\n").expect("write copy source");
    let project = root.join("architect");
    std::fs::create_dir_all(&project).expect("mkdir architect");
    std::fs::write(
        project.join(".trusty-mpm.toml"),
        "profile = \"supervisor\"\n",
    )
    .expect("write project profile");
    Fixture {
        _dir: dir,
        home,
        cwd,
        anchor,
        project,
    }
}

// #12750, #10429: allowed destinations resolve on disk; host `/tmp` state must not decide them.
/// A directory under the fixture's tempdir that does not exist.
pub(crate) fn scratch(fx: &Fixture) -> String {
    let root = fx.home.parent().expect("fixture home has a parent");
    root.join("scratch").display().to_string()
}

/// Why: the tests name `/tmp/...` as a path outside every anchor. A fixture
/// under `/tmp` (Linux with TMPDIR unset, or TMPDIR=/tmp) puts `/tmp` above
/// the anchor, and the guard rightly refuses it.
/// What: the system temp dir, unless it is `/tmp` or sits under it; then
/// `/var/tmp`, which no test names.
/// Test: `fixture_base_is_never_under_tmp`.
// #12419: tests independent of TMPDIR (CI /tmp)
fn fixture_base() -> PathBuf {
    let tmp = std::env::temp_dir();
    let under_tmp = |p: &Path| {
        let canon = |q: &Path| std::fs::canonicalize(q).unwrap_or_else(|_| q.to_path_buf());
        canon(p).starts_with(canon(Path::new("/tmp")))
    };
    if under_tmp(&tmp) {
        PathBuf::from("/var/tmp")
    } else {
        tmp
    }
}

#[test]
fn fixture_base_is_never_under_tmp() {
    let fx = fixture();
    let tmp = std::fs::canonicalize("/tmp").unwrap_or_else(|_| PathBuf::from("/tmp"));
    assert!(
        !fx.home.starts_with(&tmp),
        "fixture home under /tmp: {:?}",
        fx.home
    );
}

/// A PM session: a known home, no supervisor stamp.
pub(crate) fn pm_env(fx: &Fixture) -> HookEnv {
    HookEnv {
        home: Some(fx.home.clone()),
        ..HookEnv::default()
    }
}

/// The fully granted Architect: stamp, launch directory and allowlist agree,
/// the hook's parent is the `claude` tm launched and recorded, and Bob's
/// presence is proven (#8878 PR2a: a live grant sealed with [`test_key`]).
pub(crate) fn architect_env(fx: &Fixture) -> HookEnv {
    let env = HookEnv {
        presence_key: key_lookup(),
        ..bound_env(fx)
    };
    grant_idle(fx, 0);
    env
}

/// The bound Architect with no presence grant and no key (#8878 PR2a).
pub(crate) fn bound_env(fx: &Fixture) -> HookEnv {
    launch_record(fx, ARCHITECT, &fx.project);
    HookEnv {
        claude: table(architect_table()),
        ..spoof_env(fx)
    }
}

/// The grant key the unit tests seal with (#8878 PR2a).
pub(crate) fn test_key() -> trusty_mpm::core::presence_key::GrantKey {
    trusty_mpm::core::presence_key::GrantKey::from_bytes([3; 32])
}

/// A [`KeyLookup`] answering [`test_key`].
pub(crate) fn key_lookup() -> KeyLookup {
    KeyLookup::new(|| Ok(Some(test_key())))
}

/// Mint a grant for [`ARCHITECT`] last used `idle_secs` ago.
pub(crate) fn grant_idle(fx: &Fixture, idle_secs: u64) -> PathBuf {
    let now = trusty_mpm::core::presence::unix_secs(std::time::SystemTime::now());
    trusty_mpm::core::presence::mint(
        &fx.home.join(ANCHOR_ROOT),
        &ARCHITECT,
        trusty_mpm::core::presence::METHOD_LOCAL,
        &test_key(),
        now - idle_secs,
    )
    .expect("mint grant")
}

/// The environment half of the Architect, with no process behind it.
pub(crate) fn spoof_env(fx: &Fixture) -> HookEnv {
    HookEnv {
        home: Some(fx.home.clone()),
        stamp: Some("supervisor".into()),
        project_dir: Some(fx.project.clone().into_os_string()),
        ..HookEnv::default()
    }
}

/// The `claude` `tm fleet init` launched: its PID and start time.
pub(crate) const ARCHITECT: ClaudeProcess = ClaudeProcess {
    pid: 60,
    start_time: 600,
};

/// One fake process-table row: `(pid, parent, is claude)`.
pub(crate) type Row = (u32, Option<u32>, bool);

/// The hook (PID 100) run directly by the Architect's `claude` (PID 60).
pub(crate) fn architect_table() -> Vec<Row> {
    vec![(100, Some(60), false), (60, Some(1), true)]
}

/// The walk from the hook, PID 100, over `rows`, as PR 1's
/// `nearest_claude_in`: a PID's start time is `pid * 10`, and a PID absent
/// from `rows` is a table read error.
pub(crate) fn table(rows: Vec<Row>) -> ClaudeLookup {
    ClaudeLookup::new(move || {
        let find = |pid: u32| {
            rows.iter()
                .find(|row| row.0 == pid)
                .copied()
                .ok_or_else(|| format!("no pid {pid}"))
        };
        twin_arming::nearest_claude_in(
            100,
            |pid| {
                find(pid).map(|row| twin_arming::ProcessFacts {
                    parent: row.1,
                    start_time: u64::from(pid) * 10,
                })
            },
            |pid| find(pid).map(|row| row.2),
        )
    })
}

/// Write the launch record tm writes for `claude` started in `project`.
pub(crate) fn launch_record(fx: &Fixture, claude: ClaudeProcess, project: &Path) -> PathBuf {
    let record = trusty_mpm::core::twin_identity::ArmingRecord {
        pid: claude.pid,
        start_time: claude.start_time,
        project_dir: project.to_path_buf(),
        armed_at: String::new(),
    };
    architect_launch::ARCHITECT_RECORDS
        .write(&fx.home.join(ANCHOR_ROOT), &record)
        .expect("write launch record")
}

pub(crate) fn allowlist(fx: &Fixture) -> MpmConfig {
    MpmConfig {
        architect: Some(ArchitectConfig {
            projects: vec![fx.project.clone()],
            ..ArchitectConfig::default()
        }),
        ..MpmConfig::default()
    }
}

/// A main-thread payload for `tool`.
pub(crate) fn payload(fx: &Fixture, tool: &str, input: Value) -> Value {
    json!({
        "session_id": "s-1",
        "cwd": fx.cwd.display().to_string(),
        "tool_name": tool,
        "tool_input": input,
    })
}

fn pm_verdict(fx: &Fixture, tool: &str, input: Value) -> Option<String> {
    evaluate(&payload(fx, tool, input), &pm_env(fx), MpmConfig::default)
}

fn pm_bash(fx: &Fixture, command: &str) -> Option<String> {
    pm_verdict(fx, "Bash", json!({ "command": command }))
}

fn write_input(path: &Path) -> Value {
    json!({ "file_path": path.display().to_string(), "content": "x" })
}

#[test]
fn an_edit_tool_write_to_the_anchor_is_denied() {
    let fx = fixture();
    for tool in EDIT_TOOLS {
        let reason = pm_verdict(&fx, tool, write_input(&fx.anchor)).expect(tool);
        assert!(reason.contains("#8878"), "{tool}: {reason}");
        assert!(reason.contains("resolves to a trust anchor"), "{tool}");
    }
    // Through a symlink and through a hard link: the bytes land on the anchor.
    let soft = fx.cwd.join("soft.toml");
    std::os::unix::fs::symlink(&fx.anchor, &soft).expect("symlink");
    assert!(pm_verdict(&fx, "Write", write_input(&soft)).is_some());
    let hard = fx.cwd.join("hard.toml");
    std::fs::hard_link(&fx.anchor, &hard).expect("hard link");
    assert!(pm_verdict(&fx, "Write", write_input(&hard)).is_some());
    // `~` in an edit tool's path names the home too.
    let tilde = json!({ "file_path": "~/.trusty-mpm/config.toml", "content": "x" }); // path-literal: allow (guard input)
    assert!(pm_verdict(&fx, "Write", tilde).is_some());
}

#[test]
fn bash_write_shapes_onto_the_anchor_are_denied() {
    let fx = fixture();
    for command in [
        "echo x > ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "echo x >> \"$HOME/.trusty-mpm/config.toml\"", // path-literal: allow (guard input)
        "echo x | tee -a ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "cp config.toml ~/.trusty-mpm/",      // path-literal: allow (guard input)
        "cp -t ~/.trusty-mpm config.toml",    // path-literal: allow (guard input)
        "cp -R src/ ~/.trusty-mpm",           // path-literal: allow (guard input)
        "sudo cp a.txt ${HOME}/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "mv a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "ln -s /tmp/evil ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "ln -sf a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "install -m 600 a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "sed -i '' 's/a/b/' ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "sed -i.bak -e 's/a/b/' ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "sed --in-place 's/a/b/' ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "cd ~/.trusty-mpm && echo x > config.toml", // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/*.toml",      // path-literal: allow (guard input)
        "cp a.txt $DIR/config.toml",
        // #12419: a variable is refused where its literal directory is an anchor's.
        "echo x > ~/.trusty-mpm/$OUT", // path-literal: allow (guard input)
        // The documented limit: after a `cd`, `.` could be `~/.trusty-mpm`.
        "cd /tmp && cp a.txt .",
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#8878"), "{command}: {reason}");
    }
}

#[test]
fn a_relative_path_resolves_against_the_hook_cwd() {
    let fx = fixture();
    let at_home = |command: &str| {
        let mut p = payload(&fx, "Bash", json!({ "command": command }));
        p["cwd"] = json!(fx.home.display().to_string());
        evaluate(&p, &pm_env(&fx), MpmConfig::default)
    };
    assert!(at_home("cp ../work/a.txt .trusty-mpm/config.toml").is_some());
    assert!(at_home("sed -i s/a/b/ ./.trusty-mpm/config.toml").is_some());
    assert!(at_home("echo x > .trusty-mpm/notes.md").is_none());
}

#[test]
fn anchor_verbs_reach_a_nested_body() {
    let fx = fixture();
    for command in [
        "bash -c 'cp a.txt ~/.trusty-mpm/config.toml'", // path-literal: allow (guard input)
        "(mv a.txt ~/.trusty-mpm/config.toml)",         // path-literal: allow (guard input)
        "echo $(install a.txt ~/.trusty-mpm/config.toml)", // path-literal: allow (guard input)
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
}

#[test]
fn reads_and_other_writes_stay_allowed() {
    let fx = fixture();
    for command in [
        "cat ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "grep supervisor ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "sed -n 1p ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "ls ~/.trusty-mpm",              // path-literal: allow (guard input)
        "cp ~/.trusty-mpm/config.toml backup.toml", // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/notes.md", // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/",       // path-literal: allow (guard input)
        "mv ~/.trusty-mpm/sessions/s.json /tmp/s.json", // path-literal: allow (guard input)
        "ln -s ~/.trusty-mpm/logs latest", // path-literal: allow (guard input)
        "echo x > ~/.trusty-mpm/logs/tm.log", // path-literal: allow (guard input)
        "echo x > notes.md",
        "sed -i 's/a.*/b/' a.txt",
        "sed -i '' -e 's/[0-9]/x/' a.txt",
        "SP=/tmp/sp; echo x > \"$SP/out.log\"",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
    }
    let read = json!({ "file_path": fx.anchor.display().to_string() });
    assert_eq!(pm_verdict(&fx, "Read", read), None);
}

#[test]
fn the_architect_main_thread_may_write_the_anchor() {
    let fx = fixture();
    let env = architect_env(&fx);
    let write = payload(&fx, "Write", write_input(&fx.anchor));
    assert_eq!(evaluate(&write, &env, || allowlist(&fx)), None);
    let cp = payload(
        &fx,
        "Bash",
        json!({ "command": "cp a.txt ~/.trusty-mpm/config.toml" }), // path-literal: allow (guard input)
    );
    assert_eq!(evaluate(&cp, &env, || allowlist(&fx)), None);
}

/// #9755 (Q7): the grant may sit in `[architect]` or the legacy `[supervisor]`.
/// A PM edit of either table is denied; the Architect's main thread may write
/// under a legacy-only grant; and with both tables `[architect]` wins, so an
/// empty `[architect]` grants nothing whatever `[supervisor]` lists.
#[test]
fn trust_anchor_protects_both_tables() {
    let fx = fixture();
    let both = "[architect]\nprojects = []\n\n[supervisor]\nprojects = []\n";
    std::fs::write(&fx.anchor, both).expect("write both tables");
    for table in ["[architect]", "[supervisor]"] {
        let edit = json!({
            "file_path": fx.anchor.display().to_string(),
            "old_string": table,
            "new_string": format!("{table}\nprojects = [\"/x\"]"),
        });
        assert!(pm_verdict(&fx, "Edit", edit).is_some(), "{table}");
    }
    let env = architect_env(&fx);
    let write = payload(&fx, "Write", write_input(&fx.anchor));
    let grant = allowlist(&fx).architect;
    let legacy = MpmConfig {
        legacy_supervisor: grant.clone(),
        ..MpmConfig::default()
    };
    assert_eq!(evaluate(&write, &env, || legacy), None, "legacy-only grant");
    let shadowed = MpmConfig {
        architect: Some(ArchitectConfig::default()),
        legacy_supervisor: grant,
        ..MpmConfig::default()
    };
    assert!(
        evaluate(&write, &env, || shadowed).is_some(),
        "[architect] wins"
    );
}

#[test]
fn an_architect_subagent_is_denied() {
    let fx = fixture();
    let mut dispatched = payload(&fx, "Write", write_input(&fx.anchor));
    dispatched["agent_id"] = json!("agent-7");
    assert!(evaluate(&dispatched, &architect_env(&fx), || allowlist(&fx)).is_some());
    let nested = HookEnv {
        sub_agent: true,
        ..architect_env(&fx)
    };
    let write = payload(&fx, "Write", write_input(&fx.anchor));
    assert!(evaluate(&write, &nested, || allowlist(&fx)).is_some());
}

#[test]
fn an_unestablished_identity_is_denied() {
    let fx = fixture();
    // No `session_id`: the payload does not establish the main thread.
    let mut unknown = payload(&fx, "Write", write_input(&fx.anchor));
    unknown
        .as_object_mut()
        .expect("object payload")
        .remove("session_id");
    assert!(evaluate(&unknown, &architect_env(&fx), || allowlist(&fx)).is_some());
    let write = payload(&fx, "Write", write_input(&fx.anchor));
    // A stamp the allowlist does not back, and an allowlist with no stamp.
    assert!(evaluate(&write, &architect_env(&fx), MpmConfig::default).is_some());
    let unstamped = HookEnv {
        stamp: None,
        ..architect_env(&fx)
    };
    assert!(evaluate(&write, &unstamped, || allowlist(&fx)).is_some());
}

#[test]
fn an_unknown_home_denies_every_write() {
    let fx = fixture();
    let env = HookEnv::default();
    let elsewhere = fx.cwd.join("notes.md");
    let write = payload(&fx, "Write", write_input(&elsewhere));
    let reason = evaluate(&write, &env, MpmConfig::default).expect("denied");
    assert!(reason.contains("home directory is unknown"), "{reason}");
    let redirect = payload(&fx, "Bash", json!({ "command": "echo x > notes.md" }));
    assert!(evaluate(&redirect, &env, MpmConfig::default).is_some());
    // A call that writes nothing is not write-shaped.
    let ls = payload(&fx, "Bash", json!({ "command": "ls -la" }));
    assert_eq!(evaluate(&ls, &env, MpmConfig::default), None);
}

#[test]
fn an_unresolvable_target_is_denied() {
    let fx = fixture();
    let looped = fx.cwd.join("loop.toml");
    std::os::unix::fs::symlink(&looped, &looped).expect("self symlink");
    let reason = pm_verdict(&fx, "Write", write_input(&looped)).expect("denied");
    assert!(reason.contains("does not resolve"), "{reason}");
    assert!(pm_bash(&fx, "echo x > loop.toml").is_some());
}

#[test]
fn a_dangling_symlink_onto_the_anchor_is_denied() {
    let fx = fixture();
    std::fs::remove_file(&fx.anchor).expect("remove anchor");
    let dangling = fx.cwd.join("dangling.toml");
    std::os::unix::fs::symlink(&fx.anchor, &dangling).expect("symlink");
    let reason = pm_verdict(&fx, "Write", write_input(&dangling)).expect("denied");
    assert!(reason.contains("resolves to a trust anchor"), "{reason}");
    // Creating the absent anchor is a write to it.
    assert!(pm_verdict(&fx, "Write", write_input(&fx.anchor)).is_some());
}

#[test]
fn a_live_armed_record_is_an_anchor() {
    let fx = fixture();
    let armed = fx.home.join(ANCHOR_ROOT).join(ARMED_DIR);
    std::fs::create_dir_all(&armed).expect("mkdir armed");
    // Not live yet: no record exists.
    assert_eq!(
        pm_verdict(&fx, "Write", write_input(&armed.join("2.json"))),
        None
    );
    std::fs::write(armed.join("1.json"), "{}").expect("write record");
    assert!(pm_verdict(&fx, "Write", write_input(&armed.join("1.json"))).is_some());
    assert!(pm_verdict(&fx, "Write", write_input(&armed.join("2.json"))).is_some());
    assert!(pm_bash(&fx, "cp a.txt ~/.trusty-mpm/twin/armed/").is_none()); // path-literal: allow (guard input)
}

#[test]
fn an_unplaceable_write_is_denied() {
    let fx = fixture();
    let reason = pm_bash(&fx, "echo $(cat > x").expect("denied");
    assert!(reason.contains("cannot tell whether"), "{reason}");
}

/// Run `command` as the PM from `cwd`.
fn pm_bash_in(fx: &Fixture, cwd: &Path, command: &str) -> Option<String> {
    let mut p = payload(fx, "Bash", json!({ "command": command }));
    p["cwd"] = json!(cwd.display().to_string());
    evaluate(&p, &pm_env(fx), MpmConfig::default)
}

/// Make the arming directory live with one record; returns the directory.
fn arm(fx: &Fixture) -> PathBuf {
    let armed = fx.home.join(ANCHOR_ROOT).join(ARMED_DIR);
    std::fs::create_dir_all(&armed).expect("mkdir armed");
    std::fs::write(armed.join("1.json"), "{}").expect("write record");
    armed
}

#[test]
fn a_link_or_rename_source_on_an_anchor_is_denied() {
    let fx = fixture();
    for command in [
        "ln -s ~/.trusty-mpm/config.toml ~/s; cat e >> ~/s", // path-literal: allow (guard input)
        "mv ~/.trusty-mpm ~/o && printf x > ~/o/config.toml && mv ~/o ~/.trusty-mpm", // path-literal: allow (guard input)
        "ln -s ~/.trusty-mpm/config.toml link.toml", // path-literal: allow (guard input)
        "ln ~/.trusty-mpm/config.toml hard.toml",    // path-literal: allow (guard input)
        "ln -t . ~/.trusty-mpm/config.toml",         // path-literal: allow (guard input)
        "mv ~/.trusty-mpm/config.toml old.toml",     // path-literal: allow (guard input)
        "mv -t /tmp ~/.trusty-mpm",                  // path-literal: allow (guard input)
        "cp -l ~/.trusty-mpm/config.toml hard.toml", // path-literal: allow (guard input)
        "cp -s ~/.trusty-mpm/config.toml soft.toml", // path-literal: allow (guard input)
        "cp --symbolic-link ~/.trusty-mpm/config.toml soft.toml", // path-literal: allow (guard input)
        // A symlink's text is read from the link's own directory.
        "ln -s .trusty-mpm/config.toml ../home/s",
        "cd /tmp && mv .trusty-mpm o",
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#8878"), "{command}: {reason}");
    }
}

#[test]
fn bsd_install_s_and_sed_l_keep_their_operands() {
    let fx = fixture();
    for command in [
        "install -S a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "install -SC a.txt ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "sed -l -i '' s/a/b/ ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
        "sed -li '' s/a/b/ ~/.trusty-mpm/config.toml", // path-literal: allow (guard input)
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
    // GNU reads a `-i` word after the script as a file, not a suffix.
    let at_home = pm_bash_in(&fx, &fx.home, "sed -e s/a/b/ -i .trusty-mpm/config.toml");
    assert!(
        at_home.is_some(),
        "a suffix-shaped file operand was dropped"
    );
    assert_eq!(pm_bash(&fx, "sed -l -n p a.txt"), None);
}

#[test]
fn anchor_names_match_without_case() {
    let fx = fixture();
    std::fs::remove_file(&fx.anchor).expect("remove anchor");
    let root = fx.home.join(ANCHOR_ROOT);
    for path in [
        root.join("Config.TOML"),
        fx.home.join(".TRUSTY-MPM/config.toml"),
    ] {
        assert!(
            pm_verdict(&fx, "Write", write_input(&path)).is_some(),
            "allowed: {}",
            path.display()
        );
    }
    assert!(pm_bash(&fx, "cd /tmp && echo x > Config.TOML").is_some());
    let armed = arm(&fx);
    assert!(pm_verdict(&fx, "Write", write_input(&armed.join("2.JSON"))).is_some());
    assert!(pm_bash(&fx, "cd /tmp && echo x > r.JSON").is_some());
}

#[test]
fn a_q2_verb_through_xargs_is_denied() {
    let fx = fixture();
    for command in [
        "echo ~/.trusty-mpm/config.toml | xargs cp a.txt", // path-literal: allow (guard input)
        "echo config.toml | xargs cp -t ~/.trusty-mpm",    // path-literal: allow (guard input)
        "echo config.toml | xargs install -t ~/.trusty-mpm", // path-literal: allow (guard input)
        "echo ~/.trusty-mpm/config.toml | xargs sed -i s/a/b/", // path-literal: allow (guard input)
        "echo ~/.trusty-mpm | xargs -I% mv % ~/o",         // path-literal: allow (guard input)
        "echo ~/.trusty-mpm/config.toml | xargs -I{} ln -s {} ~/s", // path-literal: allow (guard input)
        "echo ~/.trusty-mpm | xargs mv -t /tmp", // path-literal: allow (guard input)
        "ls | xargs -J % cp a.txt %",
    ] {
        let reason = pm_bash(&fx, command).unwrap_or_else(|| panic!("allowed: {command}"));
        assert!(reason.contains("#8878"), "{command}: {reason}");
    }
    std::fs::create_dir_all(fx.cwd.join("out")).expect("mkdir out");
    for command in [
        "ls | xargs cp -t out",
        "ls | xargs sed -n p",
        "ls | xargs grep x",
    ] {
        assert_eq!(pm_bash(&fx, command), None, "denied: {command}");
    }
    // An entry of the `-t` directory already linked onto the anchor.
    std::os::unix::fs::symlink(&fx.anchor, fx.cwd.join("out/c.toml")).expect("symlink");
    assert!(pm_bash(&fx, "ls | xargs cp -t out").is_some());
}

#[test]
fn a_blocked_arming_dir_fences_only_the_twin_tree() {
    let fx = fixture();
    // The blocking write, and writes of the arming directory itself.
    for command in [
        "echo x > ~/.trusty-mpm/twin", // path-literal: allow (guard input)
        "install -d ~/.trusty-mpm/twin/armed", // path-literal: allow (guard input)
        "mv a.txt ~/.trusty-mpm/twin", // path-literal: allow (guard input)
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
    // Written anyway (outside the hook): only the twin tree stays fenced.
    std::fs::write(fx.home.join(ANCHOR_ROOT).join("twin"), "x").expect("block");
    assert_eq!(pm_bash(&fx, "echo x > notes.md"), None);
    assert_eq!(pm_bash(&fx, "echo x > ~/.trusty-mpm/logs.txt"), None); // path-literal: allow (guard input)
    for command in [
        "echo x > ~/.trusty-mpm/twin/armed/1.json", // path-literal: allow (guard input)
        "echo x > ~/.trusty-mpm/twin",              // path-literal: allow (guard input)
        "cd /tmp && echo x > r.json",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
}

#[test]
fn cp_parents_judges_the_full_source_path() {
    let fx = fixture();
    let reason = pm_bash(&fx, "cp --parents .trusty-mpm/config.toml ~").expect("denied");
    assert!(reason.contains("#8878"), "{reason}");
    assert_eq!(pm_bash(&fx, "cp --parents src/a.txt ~"), None);
}

#[test]
fn an_unlocatable_anchor_denies_every_write() {
    let fx = fixture();
    std::fs::remove_file(&fx.anchor).expect("remove anchor");
    std::os::unix::fs::symlink(&fx.anchor, &fx.anchor).expect("self symlink");
    let reason = pm_bash(&fx, "echo x > notes.md").expect("denied");
    assert!(reason.contains("cannot locate the"), "{reason}");
    assert_eq!(pm_bash(&fx, "ls -la"), None);
}

#[test]
fn an_unreadable_armed_dir_is_live() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let armed = fx.home.join(ANCHOR_ROOT).join(ARMED_DIR);
    std::fs::create_dir_all(&armed).expect("mkdir armed");
    // Not live: an empty, readable directory lets a `*.json` name through.
    assert_eq!(pm_bash(&fx, "cd /tmp && echo x > r.json"), None);
    std::fs::set_permissions(&armed, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let verdict = pm_bash(&fx, "cd /tmp && echo x > r.json");
    std::fs::set_permissions(&armed, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    assert!(
        verdict.is_some(),
        "an unreadable arming dir must count as live"
    );
}

/// The critic's spoof (#8878, ruling A): the supervisor stamp, a matching
/// project and the allowlist, as `TRUSTY_MPM_SESSION_PROFILE=supervisor claude`
/// run from the Architect directory produces, but no tm launch record.
#[test]
fn an_architect_stamp_without_a_launch_record_is_denied() {
    let fx = fixture();
    let spoof = HookEnv {
        home: Some(fx.home.clone()),
        stamp: Some("supervisor".into()),
        project_dir: Some(fx.project.clone().into_os_string()),
        ..HookEnv::default()
    };
    let write = payload(&fx, "Write", write_input(&fx.anchor));
    assert!(evaluate(&write, &spoof, || allowlist(&fx)).is_some());
    // The same spoof run under a real `claude` that tm never recorded.
    let unrecorded = HookEnv {
        claude: table(architect_table()),
        ..spoof_env(&fx)
    };
    assert!(evaluate(&write, &unrecorded, || allowlist(&fx)).is_some());
}

/// A launch record admits exactly the process it names (#8878, ruling A).
#[test]
fn a_launch_record_binds_one_process() {
    let write_by = |fx: &Fixture, env: &HookEnv| {
        evaluate(&payload(fx, "Write", write_input(&fx.anchor)), env, || {
            allowlist(fx)
        })
    };
    // The hook under the Architect's `claude`, with `record` on disk.
    let under_architect = |record: ClaudeProcess, project: Option<&Path>| {
        let fx = fixture();
        launch_record(&fx, record, project.unwrap_or(&fx.project));
        // #8878 PR2a: Bob's presence is proven, so only the record decides.
        grant_idle(&fx, 0);
        let env = HookEnv {
            claude: table(architect_table()),
            presence_key: key_lookup(),
            ..spoof_env(&fx)
        };
        write_by(&fx, &env)
    };
    assert_eq!(under_architect(ARCHITECT, None), None, "the real Architect");
    let other = ClaudeProcess {
        pid: 61,
        start_time: 610,
    };
    assert!(under_architect(other, None).is_some(), "another PID");
    let reused = ClaudeProcess {
        start_time: 599,
        ..ARCHITECT
    };
    assert!(under_architect(reused, None).is_some(), "the PID reused");
    let elsewhere = std::env::temp_dir();
    assert!(
        under_architect(ARCHITECT, Some(&elsewhere)).is_some(),
        "another project"
    );

    // A dead PID: the table no longer holds the recorded `claude`.
    let fx = fixture();
    let dead = HookEnv {
        claude: table(vec![(100, Some(60), false)]),
        ..architect_env(&fx)
    };
    assert!(write_by(&fx, &dead).is_some(), "a dead PID");

    // A session started from the Architect's Bash tool: the recorded
    // `claude` is not the hook's parent.
    let nested = HookEnv {
        claude: table(vec![
            (100, Some(80), false),
            (80, Some(70), false),
            (70, Some(60), false),
            (60, Some(1), true),
        ]),
        ..architect_env(&fx)
    };
    assert!(write_by(&fx, &nested).is_some(), "a nested session");
}

#[test]
fn an_unreadable_launch_record_is_denied() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture();
    let env = architect_env(&fx);
    let record = launch_record(&fx, ARCHITECT, &fx.project);
    std::fs::write(&record, "not json").expect("corrupt record");
    let write = payload(&fx, "Write", write_input(&fx.anchor));
    assert!(evaluate(&write, &env, || allowlist(&fx)).is_some());
    launch_record(&fx, ARCHITECT, &fx.project);
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let unreadable = evaluate(&write, &env, || allowlist(&fx));
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o666)).expect("chmod");
    assert!(unreadable.is_some(), "an unreadable record");
    assert!(
        evaluate(&write, &env, || allowlist(&fx)).is_some(),
        "a record other users can write"
    );
}

/// The launch records are an anchor: no PM may plant, move or edit one.
#[test]
fn the_launch_record_dir_is_an_anchor() {
    let fx = fixture();
    let dir = fx.home.join(ANCHOR_ROOT).join(ARCHITECT_DIR);
    // Absent directory: creating it or a record in it is a write to it.
    for command in [
        "echo x > ~/.trusty-mpm/architect-launch/100.architect", // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/architect-launch", // path-literal: allow (guard input)
        "cd /tmp && echo x > 100.architect",
        "cd /tmp && echo x > 100.ARCHITECT",
        // #8878 R1 critic HIGH: the session-name sidecar, placed or not.
        "echo x > ~/.trusty-mpm/architect-launch/100.architect-session", // path-literal: allow (guard input)
        "cd /tmp && echo x > 100.architect-session",
        "echo x > $D/100.architect-session",
        "cd /tmp && echo x > 100.Architect-SESSION",
        // #8939 delta critic HIGH 2: a forged `tm env` grant, unplaceable.
        "cat x > $D/1.grant",
        "cd ~/.trusty-mpm/architect-launch/envfile-grants && cat x > 1.grant", // path-literal: allow (guard input)
        "cd /tmp && echo x > 1.GRANT",
        "cd /tmp && cp g.txt envfile-grants",
        // #8981: the Architect's conversation record, placed or not.
        "echo x > ~/.trusty-mpm/architect-launch/last.architect-conversation", // path-literal: allow (guard input)
        "echo x > $D/last.architect-conversation",
        "cd /tmp && echo x > last.Architect-Conversation",
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
    launch_record(&fx, ARCHITECT, &fx.project);
    assert!(pm_verdict(&fx, "Write", write_input(&dir.join("60.architect"))).is_some());
    assert!(pm_verdict(&fx, "Write", write_input(&dir.join("notes.md"))).is_some());
    for command in [
        "mv ~/.trusty-mpm/architect-launch/60.architect ~/.trusty-mpm/architect-launch/100.architect", // path-literal: allow (guard input)
        "ln -s ~/.trusty-mpm/architect-launch/60.architect a.architect", // path-literal: allow (guard input)
        "cp a.txt ~/.trusty-mpm/architect-launch/", // path-literal: allow (guard input)
    ] {
        assert!(pm_bash(&fx, command).is_some(), "allowed: {command}");
    }
    // The distinct extension keeps other unplaceable writes open.
    assert_eq!(pm_bash(&fx, "cd /tmp && echo x > r.json"), None);
    assert_eq!(pm_bash(&fx, "cd /tmp && echo x > r.session"), None);
    assert_eq!(pm_bash(&fx, "echo x > notes.md"), None);
}

/// Point `fx.home`'s `install.toml` at a sibling config dir holding its own
/// `.trusty-mpm/config.toml`; returns that config file (#11821 P3).
fn relocate_config_dir(fx: &Fixture) -> PathBuf {
    let cfg = fx.home.with_file_name("cfg");
    std::fs::create_dir_all(cfg.join(ANCHOR_ROOT)).expect("mkdir cfg root");
    let config = cfg.join(ANCHOR_ROOT).join(CONFIG_ANCHOR);
    std::fs::write(&config, "[supervisor]\n").expect("write cfg config");
    let install = trusty_common::install_paths::install_file_path(&fx.home);
    std::fs::create_dir_all(install.parent().expect("tools dir")).expect("mkdir .trusty-tools");
    std::fs::write(
        install,
        format!("config_dir = {:?}\n", cfg.display().to_string()),
    )
    .expect("write install.toml");
    config
}

/// #11821 P3 (C1): the allowlist, twin and launch readers follow the
/// configured config dir, so the floor guards that root as well as `$HOME`'s.
#[test]
fn a_configured_config_dir_anchor_write_is_denied() {
    let fx = fixture();
    let config = relocate_config_dir(&fx);
    let root = config.parent().expect("cfg root").to_path_buf();
    for target in [
        config.clone(),
        root.join(ARMED_DIR),
        root.join(architect_launch::ARCHITECT_DIR)
            .join("60.architect"),
    ] {
        let reason = pm_verdict(&fx, "Write", write_input(&target))
            .unwrap_or_else(|| panic!("{} must be denied", target.display()));
        assert!(reason.contains("trust anchor"), "{reason}");
    }
    // `$HOME`'s root stays guarded; an ordinary file stays writable.
    assert!(pm_verdict(&fx, "Write", write_input(&fx.anchor)).is_some());
    assert_eq!(
        pm_verdict(&fx, "Write", write_input(&fx.cwd.join("a.txt"))),
        None
    );
}

/// #12439: the Slack-read lift reads `$HOME`'s `config.yaml` whatever
/// `config_dir` says, so the floor still guards that copy once it moves.
#[test]
fn a_home_config_yaml_write_is_denied_when_config_dir_moves_12439() {
    let fx = fixture();
    relocate_config_dir(&fx);
    let yaml = trusty_common::crate_config::crate_config_path_at(
        &fx.home,
        trusty_mpm::core::trusty_tools_config::CRATE_NAME,
    );
    std::fs::create_dir_all(yaml.parent().expect("crate dir")).expect("mkdir crate dir");
    std::fs::write(&yaml, "channels: {}\n").expect("write home config.yaml");
    let reason = pm_verdict(&fx, "Write", write_input(&yaml))
        .unwrap_or_else(|| panic!("{} must be denied", yaml.display()));
    assert!(reason.contains("trust anchor"), "{reason}");
    let cmd = format!("echo 'x: 1' >> {}", yaml.display());
    assert!(
        pm_bash(&fx, &cmd).is_some(),
        "a Bash write must be denied too"
    );
}

/// #12439: trusty-secrets reads `secrets.remote_hosts` from `$HOME`'s
/// trusty-common `config.yaml` whatever `config_dir` says (#11463).
#[test]
fn a_home_trusty_common_config_write_is_denied_when_config_dir_moves_12439() {
    let fx = fixture();
    relocate_config_dir(&fx);
    let yaml = trusty_common::crate_config::crate_config_path_at(&fx.home, "trusty-common");
    std::fs::create_dir_all(yaml.parent().expect("crate dir")).expect("mkdir crate dir");
    std::fs::write(&yaml, "secrets: {}\n").expect("write home config.yaml");
    let reason = pm_verdict(&fx, "Write", write_input(&yaml))
        .unwrap_or_else(|| panic!("{} must be denied", yaml.display()));
    assert!(reason.contains("trust anchor"), "{reason}");
    let cmd = format!("echo 'x: 1' >> {}", yaml.display());
    assert!(
        pm_bash(&fx, &cmd).is_some(),
        "a Bash write must be denied too"
    );
}

/// #11821 P3 (C2): `install.toml` decides where the anchors live, so the
/// enforcing floor guards it.
#[test]
fn the_install_file_is_an_anchor() {
    let fx = fixture();
    relocate_config_dir(&fx);
    let install = trusty_common::install_paths::install_file_path(&fx.home);
    let reason = pm_verdict(&fx, "Write", write_input(&install)).expect("denied");
    assert!(reason.contains("trust anchor"), "{reason}");
    let cmd = format!("echo 'config_dir = \"/tmp/x\"' > {}", install.display());
    assert!(
        pm_bash(&fx, &cmd).is_some(),
        "a Bash write must be denied too"
    );
}

/// #11821 P3: a config dir that does not resolve leaves the anchors
/// unplaceable, so every write is refused.
#[test]
fn a_broken_install_file_denies_every_write() {
    let fx = fixture();
    relocate_config_dir(&fx);
    std::fs::write(
        trusty_common::install_paths::install_file_path(&fx.home),
        "bogus = 1\n",
    )
    .expect("break install.toml");
    let reason = pm_verdict(&fx, "Write", write_input(&fx.cwd.join("a.txt"))).expect("denied");
    assert!(reason.contains("cannot locate the"), "{reason}");
    // #11821: the deny names the file and how to recover from it.
    let file = trusty_common::install_paths::install_file_path(&fx.home);
    assert!(
        reason.contains(&format!("`{}` is broken or unreadable", file.display())),
        "{reason}"
    );
    assert!(reason.contains("from your own shell"), "{reason}");
    assert!(
        reason.contains("a hooked session cannot write it"),
        "{reason}"
    );
}

/// #12322: the deny for an expanded file name names the token, the target it
/// sits in, and one literal spelling of that target, and the spelling passes.
fn assert_names_token_and_passing_form(
    fx: &Fixture,
    command: &str,
    token: &str,
    target: &str,
    passing: &str,
) {
    let reason = pm_bash(fx, command).expect("denied");
    assert!(
        reason.contains(&format!("does not evaluate `{token}` in `{target}`")),
        "{command}: {reason}"
    );
    assert!(
        reason.contains(&format!("`{passing}`")),
        "{command}: {reason}"
    );
    let retry = command.replace(target, passing);
    assert_eq!(
        pm_bash(fx, &retry),
        None,
        "the passing form is denied: {retry}"
    );
}

/// #12322: a bare `$f` (or `${f}`) file name. #12419: the directory is a
/// variable and the name ends in a protected extension, so it is refused.
#[test]
fn a_variable_file_name_deny_names_the_token_and_a_passing_form() {
    let fx = fixture();
    assert_names_token_and_passing_form(
        &fx,
        "OUT=/tmp/o; cp a.txt $OUT/$f.grant",
        "$f",
        "$OUT/$f.grant",
        "$OUT/file1",
    );
    assert_names_token_and_passing_form(
        &fx,
        "OUT=/tmp/o; cp a.txt $OUT/${f}.grant",
        "${f}",
        "$OUT/${f}.grant",
        "$OUT/file1",
    );
}

/// #12322: a variable with a literal suffix (`$f.out`).
#[test]
fn a_variable_with_a_suffix_deny_names_the_token_and_a_passing_form() {
    let fx = fixture();
    assert_names_token_and_passing_form(
        &fx,
        "OUT=/tmp/o; grep -r key src > $OUT/$f.architect",
        "$f",
        "$OUT/$f.architect",
        "$OUT/file1",
    );
}

/// #12322: a command substitution in the file name.
#[test]
fn a_command_substitution_deny_names_the_token_and_a_passing_form() {
    let fx = fixture();
    assert_names_token_and_passing_form(
        &fx,
        "OUT=/tmp/o; date > $OUT/$(date +%s).grant",
        "$(date +%s)",
        "$OUT/$(date +%s).grant",
        "$OUT/file1",
    );
}

/// #12322 fix round: the passing form a deny shows for `command`, retried in
/// place of `target`, is allowed. Returns that form.
fn shown_form_passes(fx: &Fixture, command: &str, target: &str) -> String {
    let reason = pm_bash(fx, command).expect("denied");
    let shown = reason
        .split_once("such as `")
        .and_then(|(_, rest)| rest.split_once('`'))
        .map(|(form, _)| form.to_owned())
        .unwrap_or_else(|| panic!("{command}: no passing form shown: {reason}"));
    let retry = command.replace(target, &shown);
    assert_eq!(
        pm_bash(fx, &retry),
        None,
        "the shown form is denied: {retry}"
    );
    shown
}

/// #12322 fix round (critic HIGH): with a live arming record a `*.json` name
/// is refused, so the passing form for `$f.json` drops the extension.
#[test]
fn a_json_suffix_with_live_records_shows_a_form_that_passes() {
    let fx = fixture();
    arm(&fx);
    assert_eq!(
        shown_form_passes(&fx, "OUT=/tmp/o; echo x > $OUT/$f.json", "$OUT/$f.json"),
        "$OUT/file1"
    );
    // #12419: after a `cd` the directory is unknown, so the name decides.
    assert_eq!(
        shown_form_passes(&fx, "cd /tmp && echo x > out/$f.json", "out/$f.json"),
        "out/file1"
    );
}

/// #12322 fix round: a protected extension (`*.grant`) is never shown.
#[test]
fn a_protected_extension_suffix_shows_a_form_that_passes() {
    let fx = fixture();
    assert_eq!(
        shown_form_passes(&fx, "OUT=/tmp/o; cp a.txt $OUT/$f.grant", "$OUT/$f.grant"),
        "$OUT/file1"
    );
}

/// #12322 (ruling A): when the directory is a variable the command never
/// assigns, the deny shows no form under it, since that form is refused too.
#[test]
fn an_unassigned_directory_deny_shows_no_variable_form_12322() {
    let fx = fixture();
    let reason = pm_bash(&fx, "cp a.txt $OUT/$f.grant").expect("denied");
    assert!(!reason.contains("`$OUT/file1`"), "{reason}");
    assert!(reason.contains("not a trust-anchor name"), "{reason}");
}
