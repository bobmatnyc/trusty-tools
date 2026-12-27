//! Tests for the #12127 launch keys: the record, the precedence rules, the
//! prep step and its fail-closed write.

use std::collections::BTreeSet;
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::super::settings::SPINNER_TIPS;
use super::super::tests::EnvVarGuard;
use super::*;
use crate::core::attribution::ATTRIBUTION_FOOTER;
use crate::core::claude_sandbox::{
    LAUNCH_KEYS_CLEANUP_MARKER_FILE, LaunchKeysCleanupOutcome, SandboxCleanupError, TmLaunchKeys,
    clean_tm_launch_keys_once,
};

fn write_text(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

fn hash(path: &Path) -> Vec<u8> {
    Sha256::digest(std::fs::read(path).expect("read")).to_vec()
}

const FOUR: [&str; 4] = [
    "outputStyle",
    "model",
    "autoMemoryEnabled",
    "skillOverrides",
];

/// #12077 part 4b: the three keys that left the project file in 4b.
const COMPANIONS: [&str; 3] = ["spinnerTipsEnabled", "spinnerTipsOverride", "attribution"];

/// The three companion keys at the values tm used to write into the project file.
fn tm_companions() -> Value {
    json!({
        "spinnerTipsEnabled": true,
        "spinnerTipsOverride": {"tips": SPINNER_TIPS},
        "attribution": {"commit": ATTRIBUTION_FOOTER, "pr": ATTRIBUTION_FOOTER},
    })
}

/// `keys` with the three companion keys at tm's values laid over it.
fn with_companions(keys: Value) -> Value {
    let mut merged = keys;
    if let (Some(map), Some(extra)) = (merged.as_object_mut(), tm_companions().as_object()) {
        map.extend(extra.clone());
    }
    merged
}

/// The skills the table turns off for a Rust project.
fn rust_skills_off() -> BTreeSet<&'static str> {
    crate::core::skill_overrides::irrelevant_skills(&BTreeSet::from(["rust-engineer".to_owned()]))
}

/// #13493: a launch keeps every `skillOverrides` entry set by hand in a project
/// file tm never wrote, the ones tm's table also turns off included, and leaves
/// those to the file; a second launch changes nothing.
#[test]
#[serial_test::serial]
fn prepare_session_keeps_hand_set_skill_overrides_13493() {
    let sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let home = sandbox.home();
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("marker");
    assert!(rust_skills_off().contains("breeze-voice"));
    let hand_set = json!({"breeze-voice": "off", "my-skill": "off", "xlsx": "off"});
    let permissions = json!({"deny": ["Workflow"]});
    let settings = project.join(".claude").join("settings.json");
    write_text(
        &settings,
        &json!({"skillOverrides": hand_set, "permissions": permissions}).to_string(),
    );
    let fw = crate::core::paths::FrameworkPaths::under(&home);

    for launch in ["first", "second"] {
        super::super::prepare_session_with_home(&fw, project, None, false, Some(home.as_path()))
            .expect("prep succeeds");
        let file = read_json(&settings);
        assert_eq!(file["skillOverrides"], hand_set, "{launch} launch: {file}");
        assert_eq!(file["permissions"], permissions, "{launch} launch: {file}");
        let record = read_launch_keys(project)
            .expect("readable")
            .expect("recorded");
        assert!(
            record["skillOverrides"].get("breeze-voice").is_none(),
            "{launch} launch: {record:?}"
        );
    }
}

/// #12127: a record written for a dir reads back for it, under the harness
/// dir; a dir with none reads `None`.
#[test]
fn a_record_round_trips_through_its_dir_12127() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let dir = tmp.path().join("ws");
    std::fs::create_dir_all(&dir).expect("mkdir");
    assert_eq!(read_launch_keys(&dir).expect("no record"), None);
    let keys = launch_keys_for(&dir, "trusty-mpm", SessionProfile::Pm, None);
    let path = write_launch_keys(&dir, &keys).expect("the record writes");
    // The record sits under the canonical dir's harness (`/tmp` is a link on macOS).
    let canonical = std::fs::canonicalize(&dir).expect("canonical");
    assert!(path.starts_with(crate::core::harness_root::harness_dir(&canonical)));
    assert_eq!(path, record_path(&dir));
    assert_eq!(read_launch_keys(&dir).expect("readable"), Some(keys));
}

/// #12127 (b): with no user value in either file, each key carries the value
/// the old project-tier write set; only an Architect gets `model`.
#[test]
fn the_record_carries_each_key_with_the_old_value_12127() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let off = BTreeSet::from(["xlsx", "pdf"]);
    let architect = launch_keys_for(tmp.path(), "tm-arch", SessionProfile::Architect, Some(&off));
    assert_eq!(
        Value::Object(architect),
        with_companions(json!({
            "outputStyle": "tm-arch",
            "autoMemoryEnabled": false,
            "model": ARCHITECT_MODEL,
            "skillOverrides": {"pdf": "off", "xlsx": "off"},
        }))
    );
    let pm = launch_keys_for(tmp.path(), "trusty-mpm", SessionProfile::Pm, None);
    assert_eq!(
        Value::Object(pm),
        with_companions(json!({"outputStyle": "trusty-mpm", "autoMemoryEnabled": false})),
        "a partial detection delivers no skillOverrides; a PM gets no model"
    );
}

/// #12127: where the old write let a user's value win, the flag tier stays
/// out of its way; where the old write overwrote the project file, it does not.
#[test]
fn a_user_value_keeps_winning_where_it_used_to_12127() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let ws = tmp.path();
    let claude = ws.join(".claude");
    let off = BTreeSet::from(["xlsx", "pdf", "docx"]);
    write_text(
        &claude.join("settings.local.json"),
        r#"{"outputStyle": "mine", "autoMemoryEnabled": true, "skillOverrides": {"xlsx": "on"}}"#,
    );
    write_text(
        &claude.join("settings.json"),
        r#"{"model": "sonnet", "skillOverrides": {"pdf": "on"}}"#,
    );
    let keys = launch_keys_for(ws, "trusty-mpm", SessionProfile::Architect, Some(&off));
    assert_eq!(
        Value::Object(keys),
        with_companions(json!({"skillOverrides": {"docx": "off"}}))
    );

    // A project-file style alone was overwritten before; the flag tier wins too.
    write_text(&claude.join("settings.local.json"), "{}");
    write_text(
        &claude.join("settings.json"),
        r#"{"outputStyle": "theirs"}"#,
    );
    let keys = launch_keys_for(ws, "trusty-mpm", SessionProfile::Pm, Some(&off));
    assert_eq!(keys["outputStyle"], json!("trusty-mpm"));

    // A `skillOverrides` that is not an object: the old write skipped the file.
    write_text(
        &claude.join("settings.json"),
        r#"{"skillOverrides": "off"}"#,
    );
    let keys = launch_keys_for(ws, "trusty-mpm", SessionProfile::Pm, Some(&off));
    assert!(keys.get("skillOverrides").is_none(), "{keys:?}");
}

/// #12127 (a)+(c): a default launch leaves `settings.local.json`
/// byte-identical, writes none of the four keys into the project file or the
/// home `~/.claude/settings.json`, removes the values an earlier release left
/// and keeps the user's, and records the keys for the launch.
///
/// The project and home files are not hashed whole: the hooks, `enabledPlugins`
/// and `statusLine` writers (#12077 rows 5, 7, 8, 10) still write them until
/// parts 4b to 4d land.
#[test]
#[serial_test::serial]
fn prepare_session_writes_none_of_the_four_keys_12127() {
    // #12077: the body names `LAUNCH_KEYS_CLEANUP_MARKER_FILE`, so the #9123
    // scan counts it as a credential test; the sandbox moves `$HOME` itself.
    let sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let sandbox_home = sandbox.home();
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    std::fs::write(project.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("marker");
    let tm_skill = *rust_skills_off()
        .iter()
        .next()
        .expect("a Rust project turns one off");
    let claude = project.join(".claude");
    write_text(
        &claude.join("settings.json"),
        &json!({
            "theme": "dark",
            "outputStyle": "trusty-mpm",
            "autoMemoryEnabled": false,
            // #13493: tm's tips mark the file as one an earlier launch wrote.
            "spinnerTipsOverride": {"tips": SPINNER_TIPS},
            "skillOverrides": {tm_skill: "off", "my-skill": "on"},
        })
        .to_string(),
    );
    let local = claude.join("settings.local.json");
    write_text(&local, r#"{"spinnerTipsEnabled": false}"#);
    let home_settings = sandbox_home.join(".claude").join("settings.json");
    write_text(&home_settings, r#"{"theme": "light"}"#);
    let local_before = hash(&local);
    let fw = crate::core::paths::FrameworkPaths::under(&sandbox_home);

    super::super::prepare_session_with_home(
        &fw,
        project,
        None,
        false,
        Some(sandbox_home.as_path()),
    )
    .expect("prep succeeds");

    assert_eq!(
        hash(&local),
        local_before,
        "settings.local.json is never written"
    );
    let file = read_json(&claude.join("settings.json"));
    assert_eq!(file["theme"], json!("dark"));
    assert_eq!(file["skillOverrides"], json!({"my-skill": "on"}), "{file}");
    for key in ["outputStyle", "autoMemoryEnabled", "model"] {
        assert!(
            file.get(key).is_none(),
            "{key} left in the project file: {file}"
        );
    }
    let home = read_json(&home_settings);
    for key in FOUR {
        assert!(
            home.get(key).is_none(),
            "{key} written to ~/.claude: {home}"
        );
    }
    let record = read_launch_keys(project)
        .expect("readable")
        .expect("recorded");
    assert_eq!(record["outputStyle"], json!("trusty-mpm"));
    assert_eq!(record["autoMemoryEnabled"], json!(false));
    assert_eq!(record["skillOverrides"][tm_skill], json!("off"));
    // #12077 part 4b: the local file's `spinnerTipsEnabled` keeps winning.
    assert!(record.get("spinnerTipsEnabled").is_none(), "{record:?}");
    assert!(
        project
            .join(".trusty-mpm")
            .join(LAUNCH_KEYS_CLEANUP_MARKER_FILE)
            .exists()
    );
}

/// #12127 (d), Fail-Open Check: a record that cannot be written refuses the
/// launch with a fatal error, never a warning the caller launches past.
#[test]
#[serial_test::serial]
fn an_unwritable_record_refuses_the_prepared_launch_12127() {
    let tmp_home = crate::test_support::hermetic_temp_dir();
    let _home = EnvVarGuard::set("HOME", tmp_home.path());
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    // A file where the record directory goes, so the stage cannot create it.
    let blocker = record_path(project)
        .parent()
        .expect("record dir")
        .to_path_buf();
    write_text(&blocker, "not a directory");
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());

    let err =
        super::super::prepare_session_with_home(&fw, project, None, false, Some(tmp_home.path()))
            .expect_err("an unwritable record must refuse the launch");
    // #12077 row 13: the launch reads the current record first, to keep its
    // excludes, so the blocker now refuses at the read.
    assert!(
        matches!(err, PrepError::LaunchKeys(LaunchKeysError::Read { .. })),
        "{err}"
    );
    assert!(err.is_fatal(), "{err}");
    assert!(err.to_string().contains("launch-settings"), "{err}");
}

/// Plant tm's model record for `project`: `model` written into its settings.
fn plant_model_record(project: &Path, model: &str) {
    let key = project
        .join(".claude")
        .join("settings.json")
        .display()
        .to_string();
    write_text(
        &crate::core::harness_root::harness_dir(project).join("tm-written-model.json"),
        &json!({ key: model }).to_string(),
    );
}

/// #12127 (c): `model` goes only when it equals the value tm's record holds;
/// a different value stays.
#[test]
fn a_model_tm_recorded_is_removed_and_any_other_kept_12127() {
    for (on_disk, removed) in [("opus", true), ("sonnet", false)] {
        let tmp = crate::test_support::hermetic_temp_dir();
        let project = tmp.path();
        plant_model_record(project, "opus");
        let settings = project.join(".claude").join("settings.json");
        write_text(&settings, &json!({ "model": on_disk }).to_string());
        assert_eq!(
            super::super::architect_model::recorded_model(project).expect("readable"),
            Some("opus".to_owned())
        );
        deliver_launch_keys(project, "trusty-mpm", SessionProfile::Pm).expect("delivered");
        let file = read_json(&settings);
        assert_eq!(file.get("model").is_none(), removed, "{on_disk}: {file}");
    }
}

/// #12127 (c): with no record, tm owns no `model`, so it stays.
#[test]
fn an_unrecorded_model_is_kept_12127() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let settings = project.join(".claude").join("settings.json");
    write_text(&settings, r#"{"model": "opus"}"#);
    deliver_launch_keys(project, "trusty-mpm", SessionProfile::Architect).expect("delivered");
    assert_eq!(read_json(&settings)["model"], json!("opus"));
    let record = read_launch_keys(project)
        .expect("readable")
        .expect("recorded");
    assert!(
        record.get("model").is_none(),
        "the user's model keeps winning"
    );
}

/// #12127: a cleanup failure never refuses the launch: no marker, and the
/// keys are still recorded.
#[test]
fn the_launch_key_pass_never_refuses_12127() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let settings = project.join(".claude").join("settings.json");
    write_text(&settings, "{ not json");
    deliver_launch_keys(project, "trusty-mpm", SessionProfile::Pm).expect("never refused");
    assert_eq!(
        std::fs::read_to_string(&settings).expect("read"),
        "{ not json"
    );
    assert!(
        !project
            .join(".trusty-mpm")
            .join(LAUNCH_KEYS_CLEANUP_MARKER_FILE)
            .exists()
    );
    assert!(read_launch_keys(project).expect("readable").is_some());
}

/// #12077 row 13: a launch rewrites the record, and keeps the
/// `claudeMdExcludes` `tm doctor --fix` stored on it.
#[test]
fn deliver_keeps_the_recorded_claude_md_excludes_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    set_launch_key(project, "claudeMdExcludes", json!(["/anc/CLAUDE.md"])).expect("recorded");
    deliver_launch_keys(project, "trusty-mpm", SessionProfile::Pm).expect("delivered");
    let record = read_launch_keys(project)
        .expect("readable")
        .expect("recorded");
    assert_eq!(record["claudeMdExcludes"], json!(["/anc/CLAUDE.md"]));
    assert_eq!(record["outputStyle"], json!("trusty-mpm"));
}

/// #12077 row 13, Fail-Open Check: a record that cannot be read refuses the
/// launch and stays as it is, so the excludes on it are never dropped unseen.
#[test]
fn deliver_refuses_over_an_unreadable_record_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let record = record_path(project);
    write_text(&record, "{ not json");
    let err = deliver_launch_keys(project, "trusty-mpm", SessionProfile::Pm)
        .expect_err("an unreadable record refuses the launch");
    assert!(
        err.to_string().contains(&record.display().to_string()),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(&record).expect("read"),
        "{ not json"
    );
}

/// #12077 row 13 (Architect 13:24Z): the repair path refuses on a git error
/// even when no project record exists anywhere, and writes nothing.
#[test]
fn add_launch_exclude_refuses_on_a_git_error_with_no_project_record_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path().join("ws");
    std::fs::create_dir_all(&project).expect("mkdir");
    write_text(&project.join(".git"), "gitdir: /nonexistent/12077\n");
    let state = tmp.path().join("state");
    let err = add_launch_exclude(&project, Some(&state), Path::new("/anc/CLAUDE.md"))
        .expect_err("a git error refuses the repair");
    assert!(matches!(err, LaunchKeysError::Identity { .. }), "{err}");
    assert!(!state.exists(), "nothing written under the state root");
    assert!(
        !record_path(&project).exists(),
        "no directory record written"
    );
}

/// tm's launch values for a launch whose style, model and skills match nothing
/// in the fixtures below, so only the companion keys are in play.
fn ours_without_four() -> TmLaunchKeys {
    TmLaunchKeys {
        output_style: "trusty-mpm".to_owned(),
        model: None,
        skills_off: Some(BTreeSet::new()),
    }
}

fn marker(project: &Path) -> std::path::PathBuf {
    project
        .join(".trusty-mpm")
        .join(LAUNCH_KEYS_CLEANUP_MARKER_FILE)
}

/// #12077 part 4b: with no user value, the record carries the spinner tips and
/// the attribution footer at the values the project-file write used to set.
#[test]
fn the_record_carries_the_spinner_tips_and_attribution_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let keys = launch_keys_for(tmp.path(), "trusty-mpm", SessionProfile::Pm, None);
    let tm = tm_companions();
    for key in COMPANIONS {
        assert_eq!(keys.get(key), tm.get(key), "{key}: {keys:?}");
    }
}

/// #12077 part 4b: a value the user set at any of the three keys, in either
/// project settings file, leaves that key out of the record and only that key.
#[test]
fn a_user_companion_value_keeps_winning_12077() {
    let user = json!({
        "spinnerTipsEnabled": false,
        "spinnerTipsOverride": {"tips": ["mine"]},
        "attribution": {"commit": "", "pr": ""},
    });
    for file in ["settings.json", "settings.local.json"] {
        for key in COMPANIONS {
            let tmp = crate::test_support::hermetic_temp_dir();
            let ws = tmp.path();
            write_text(
                &ws.join(".claude").join(file),
                &json!({ key: user[key] }).to_string(),
            );
            let keys = launch_keys_for(ws, "trusty-mpm", SessionProfile::Pm, None);
            assert!(keys.get(key).is_none(), "{file} {key}: {keys:?}");
            for other in COMPANIONS.iter().filter(|k| **k != key) {
                assert_eq!(
                    keys.get(*other),
                    tm_companions().get(*other),
                    "{file} {key}: {other} still rides inline"
                );
            }
        }
    }
}

/// #12077 part 4b: a launch writes none of the three keys into the project
/// file, and the launch runs with them from the record.
#[test]
#[serial_test::serial]
fn prepare_session_writes_none_of_the_companion_keys_12077() {
    let tmp_home = crate::test_support::hermetic_temp_dir();
    let _home = EnvVarGuard::set("HOME", tmp_home.path());
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let claude = project.join(".claude");
    write_text(&claude.join("settings.json"), r#"{"theme": "dark"}"#);
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());

    super::super::prepare_session_with_home(&fw, project, None, false, Some(tmp_home.path()))
        .expect("prep succeeds");

    let file = read_json(&claude.join("settings.json"));
    assert_eq!(file["theme"], json!("dark"));
    for key in COMPANIONS {
        assert!(file.get(key).is_none(), "{key} written: {file}");
    }
    assert!(!claude.join("settings.local.json").exists());
    let effective = effective_settings(project);
    for key in COMPANIONS {
        assert_eq!(effective.get(key), tm_companions().get(key), "{key}");
    }
}

/// #12077 (a, g): a default launch leaves a clean project's settings files
/// byte-identical — content, key order, final newline or its absence — and
/// writes no `statusLine` into the user tier.
#[test]
#[serial_test::serial]
fn a_default_launch_leaves_clean_project_files_byte_identical_12077() {
    let tmp_home = crate::test_support::hermetic_temp_dir();
    let _home = EnvVarGuard::set("HOME", tmp_home.path());
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let claude = project.join(".claude");
    let shared =
        "{\n  \"zeta\": true,\n  \"theme\": \"dark\",\n  \"alpha\": {\"b\": 1, \"a\": 2}\n}";
    let local = "{\"permissions\": {\"allow\": [\"Bash(ls)\"]}, \"env\": {\"Z\": \"1\"}}\n";
    write_text(&claude.join("settings.json"), shared);
    write_text(&claude.join("settings.local.json"), local);
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());

    super::super::prepare_session_with_home(&fw, project, None, false, Some(tmp_home.path()))
        .expect("prep succeeds");

    assert_eq!(
        std::fs::read_to_string(claude.join("settings.json")).expect("read"),
        shared
    );
    assert_eq!(
        std::fs::read_to_string(claude.join("settings.local.json")).expect("read"),
        local
    );
    let user = tmp_home.path().join(".claude").join("settings.json");
    assert!(!user.exists(), "{}", user.display());
}

/// #12077 (a): a default launch in a project with no settings files leaves
/// them absent.
#[test]
#[serial_test::serial]
fn a_default_launch_leaves_absent_project_files_absent_12077() {
    let tmp_home = crate::test_support::hermetic_temp_dir();
    let _home = EnvVarGuard::set("HOME", tmp_home.path());
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());

    super::super::prepare_session_with_home(&fw, project, None, false, Some(tmp_home.path()))
        .expect("prep succeeds");

    for name in ["settings.json", "settings.local.json"] {
        let path = project.join(".claude").join(name);
        assert!(!path.exists(), "{} was created", path.display());
    }
}

/// #12077 part 4b (c): the one-time cleanup removes each of the three keys
/// only when its whole value equals tm's, and keeps every edited value.
/// Install one plugin into the managed `CLAUDE_CONFIG_DIR` under `$HOME`.
fn install_managed_plugin(key: &str) {
    let config = crate::core::trusty_tools_config::managed_claude_config_dir()
        .expect("a managed config dir under the test home");
    write_text(
        &config.join("plugins").join("installed_plugins.json"),
        &json!({"plugins": {key: [{"scope": "user"}]}}).to_string(),
    );
}

/// #12077 (a): with a plugin installed, a default launch still leaves the
/// project's settings files byte-identical (or absent); tm's default-deny
/// `enabledPlugins` decision rides on the launch's `--settings` record. An
/// `enabledPlugins` copy a prior tm wrote cannot be told apart from an
/// operator's identical hand edit, so it is left in place.
#[test]
#[serial_test::serial]
fn a_launch_with_plugins_installed_leaves_the_project_byte_identical_12077() {
    const PLUGIN: &str = "aws-core@claude-plugins-official";
    let prior_copy = format!("{{\"zeta\": 1, \"enabledPlugins\": {{\"{PLUGIN}\": false}}}}");
    let cases: [Option<&str>; 3] = [
        Some("{\n  \"zeta\": true,\n  \"theme\": \"dark\"\n}"),
        Some(&prior_copy),
        None,
    ];
    for shared in cases {
        let tmp_home = crate::test_support::hermetic_temp_dir();
        let _home = EnvVarGuard::set("HOME", tmp_home.path());
        install_managed_plugin(PLUGIN);
        let tmp = crate::test_support::hermetic_temp_dir();
        let project = tmp.path();
        let settings = project.join(".claude").join("settings.json");
        if let Some(text) = shared {
            write_text(&settings, text);
        }
        let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());

        super::super::prepare_session_with_home(&fw, project, None, false, Some(tmp_home.path()))
            .expect("prep succeeds");

        match shared {
            Some(text) => assert_eq!(std::fs::read_to_string(&settings).expect("read"), text),
            None => assert!(!settings.exists(), "{} was created", settings.display()),
        }
        assert_eq!(
            effective_settings(project)["enabledPlugins"][PLUGIN],
            json!(false),
            "the launch denies the plugin through its record"
        );
    }
}

/// #12077: a plugin choice in `settings.local.json` keeps winning, as it did
/// over the old project-file write, so the record leaves that key out.
#[test]
#[serial_test::serial]
fn a_local_plugin_choice_keeps_winning_over_the_record_12077() {
    const PLUGIN: &str = "aws-core@claude-plugins-official";
    let tmp_home = crate::test_support::hermetic_temp_dir();
    let _home = EnvVarGuard::set("HOME", tmp_home.path());
    install_managed_plugin(PLUGIN);
    install_managed_plugin_also("pdf-tools@claude-plugins-official");
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let local = project.join(".claude").join("settings.local.json");
    write_text(
        &local,
        &json!({"enabledPlugins": {PLUGIN: true}}).to_string(),
    );
    let fw = crate::core::paths::FrameworkPaths::under(tmp_home.path());

    super::super::prepare_session_with_home(&fw, project, None, false, Some(tmp_home.path()))
        .expect("prep succeeds");

    let record = read_launch_keys(project)
        .expect("readable")
        .expect("recorded");
    let plugins = &record["enabledPlugins"];
    assert!(plugins.get(PLUGIN).is_none(), "{record:?}");
    assert_eq!(plugins["pdf-tools@claude-plugins-official"], json!(false));
}

/// Add a second plugin beside [`install_managed_plugin`]'s.
fn install_managed_plugin_also(key: &str) {
    let config = crate::core::trusty_tools_config::managed_claude_config_dir()
        .expect("a managed config dir under the test home");
    let index = config.join("plugins").join("installed_plugins.json");
    let mut value = read_json(&index);
    value["plugins"][key] = json!([{"scope": "user"}]);
    write_text(&index, &value.to_string());
}

#[test]
fn tms_companion_values_are_removed_and_edits_kept_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let ws = tmp.path();
    let settings = ws.join(".claude").join("settings.json");
    write_text(
        &settings,
        &with_companions(json!({"theme": "dark"})).to_string(),
    );
    let outcome = clean_tm_launch_keys_once(ws, &ours_without_four()).expect("cleanup");
    let LaunchKeysCleanupOutcome::Cleaned { mut removed, kept } = outcome else {
        panic!("{outcome:?}");
    };
    removed.sort();
    assert_eq!(
        removed,
        ["attribution", "spinnerTipsEnabled", "spinnerTipsOverride"]
    );
    assert!(kept.is_empty(), "{kept:?}");
    assert_eq!(read_json(&settings), json!({"theme": "dark"}));

    // Edited values stay, the file byte-identical: one tip of tm's list, and
    // an attribution whose `commit` alone is tm's footer.
    let tmp = crate::test_support::hermetic_temp_dir();
    let ws = tmp.path();
    let settings = ws.join(".claude").join("settings.json");
    let text = json!({
        "spinnerTipsEnabled": false,
        "spinnerTipsOverride": {"tips": [SPINNER_TIPS[0]]},
        "attribution": {"commit": ATTRIBUTION_FOOTER, "pr": "mine"},
    })
    .to_string();
    write_text(&settings, &text);
    let outcome = clean_tm_launch_keys_once(ws, &ours_without_four()).expect("cleanup");
    let LaunchKeysCleanupOutcome::Cleaned { removed, mut kept } = outcome else {
        panic!("{outcome:?}");
    };
    kept.sort();
    assert!(removed.is_empty(), "{removed:?}");
    assert_eq!(
        kept,
        ["attribution", "spinnerTipsEnabled", "spinnerTipsOverride"]
    );
    assert_eq!(std::fs::read_to_string(&settings).expect("read"), text);
}

/// Set `path`'s mode.
#[cfg(unix)]
fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

/// Drop `path` to `mode`; `false` (mode restored to `back`) when this runner
/// ignores it, as root does.
#[cfg(unix)]
fn deny(path: &Path, mode: u32, back: u32) -> bool {
    chmod(path, mode);
    let denied = if path.is_dir() {
        std::fs::write(path.join("probe"), b"x").is_err()
    } else {
        std::fs::read(path).is_err()
    };
    if !denied {
        chmod(path, back);
        eprintln!("skipped: this runner ignores the mode");
    }
    denied
}

/// #12077 part 4b, Fail-Open Check (write arm): a cleanup whose rewrite cannot
/// be published is an error naming the file; the launch goes ahead with no
/// marker, so a later launch retries, and its record leaves out the keys the
/// file still carries, so the launch does not run as if they were gone.
#[cfg(unix)]
#[test]
fn a_companion_publish_failure_is_an_error_and_writes_no_marker_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let claude = project.join(".claude");
    let settings = claude.join("settings.json");
    let text = tm_companions().to_string();
    write_text(&settings, &text);
    write_text(&crate::core::settings_lock::lock_sidecar(&settings), "");
    if !deny(&claude, 0o555, 0o755) {
        return;
    }
    let cleanup = clean_tm_launch_keys_once(project, &ours_without_four());
    let delivered = deliver_launch_keys(project, "trusty-mpm", SessionProfile::Pm);
    chmod(&claude, 0o755);

    let err = cleanup.expect_err("a publish failure is an error");
    assert!(matches!(err, SandboxCleanupError::Write { .. }), "{err}");
    assert!(
        err.to_string().contains(&settings.display().to_string()),
        "{err}"
    );
    delivered.expect("a cleanup failure never refuses the launch");
    assert!(
        !marker(project).exists(),
        "no marker after a failed cleanup"
    );
    assert_eq!(std::fs::read_to_string(&settings).expect("read"), text);
    let record = read_launch_keys(project)
        .expect("readable")
        .expect("recorded");
    for key in COMPANIONS {
        assert!(
            record.get(key).is_none(),
            "{key} doubled inline: {record:?}"
        );
    }
    let effective = effective_settings(project);
    for key in COMPANIONS {
        assert_eq!(effective.get(key), tm_companions().get(key), "{key}");
    }
}

/// #12077 part 4b, Fail-Open Check (read arm): a settings file that cannot be
/// read fails the cleanup with an error naming it and leaves no marker; the
/// launch goes ahead and carries the three keys inline, as Claude Code cannot
/// read that file either.
#[cfg(unix)]
#[test]
fn an_unreadable_settings_file_fails_the_cleanup_and_keeps_no_marker_12077() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let project = tmp.path();
    let settings = project.join(".claude").join("settings.json");
    write_text(&settings, &tm_companions().to_string());
    if !deny(&settings, 0o000, 0o644) {
        return;
    }
    let cleanup = clean_tm_launch_keys_once(project, &ours_without_four());
    let delivered = deliver_launch_keys(project, "trusty-mpm", SessionProfile::Pm);
    chmod(&settings, 0o644);

    let err = cleanup.expect_err("an unreadable file is an error");
    assert!(matches!(err, SandboxCleanupError::Read(_)), "{err}");
    assert!(
        err.to_string().contains(&settings.display().to_string()),
        "{err}"
    );
    delivered.expect("a cleanup failure never refuses the launch");
    assert!(
        !marker(project).exists(),
        "no marker after a failed cleanup"
    );
    let record = read_launch_keys(project)
        .expect("readable")
        .expect("recorded");
    for key in COMPANIONS {
        assert_eq!(record.get(key), tm_companions().get(key), "{key}");
    }
}
