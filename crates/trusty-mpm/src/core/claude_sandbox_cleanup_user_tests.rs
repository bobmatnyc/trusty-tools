//! Tests for the #12077 one-time removal of the sandbox keys tm 1.14.14 and
//! 1.14.15 wrote into tm's user tier, `<config_dir>/settings.json`, and for
//! the role-record delete at the end of the same pass.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::*;
use crate::core::session_launch::{SandboxInputs, SandboxRole, apply_launch_sandbox, user_policy};
use crate::secret_source::test_env::EnvVarGuard;

/// The hosts both tags wrote: `sandbox_settings.rs:78-85` at
/// `trusty-mpm-v1.14.14` and at `trusty-mpm-v1.14.15`.
const TAG_DOMAINS: [&str; 6] = [
    "github.com",
    "api.github.com",
    "crates.io",
    "static.crates.io",
    "index.crates.io",
    "registry.npmjs.org",
];

/// The denied variables both tags wrote: `sandbox_settings.rs:90-102` at
/// `trusty-mpm-v1.14.14` and at `trusty-mpm-v1.14.15`.
const TAG_ENV_VARS: [&str; 11] = [
    "ANTHROPIC_API_KEY",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENROUTER_API_KEY",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "TELEGRAM_BOT_TOKEN",
    "SLACK_BOT_TOKEN",
    "SLACK_APP_TOKEN",
    "CARGO_REGISTRY_TOKEN",
    "NPM_TOKEN",
];

/// A canonical temp root with a workspace, a home and a tm config dir under
/// it; never the operator's real config dir.
struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ws: PathBuf,
    home: PathBuf,
    config: PathBuf,
}

impl Fx {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(tmp.path()).expect("canonical");
        let (ws, home, config) = (
            root.join("ws"),
            root.join("home"),
            root.join("claude-config"),
        );
        for dir in [&ws, &home, &config] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        Self {
            _tmp: tmp,
            root,
            ws,
            home,
            config,
        }
    }

    fn user_file(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    fn user_marker(&self) -> PathBuf {
        self.config.join(USER_CLEANUP_MARKER_FILE)
    }

    fn project_file(&self) -> PathBuf {
        self.ws.join(".claude/settings.json")
    }

    fn project_marker(&self) -> PathBuf {
        self.ws.join(".trusty-mpm").join(CLEANUP_MARKER_FILE)
    }

    fn record(&self) -> PathBuf {
        self.ws.join(".trusty-mpm").join(ROLE_RECORD_FILE)
    }

    fn clean(&self) -> Result<UserCleanupOutcome, SandboxCleanupError> {
        clean_tm_user_sandbox_keys_once(&self.config, &self.home)
    }

    /// The shared launch step, as every launch path runs it.
    fn launch(&self) {
        let inputs = SandboxInputs::new(&self.ws, &self.home);
        apply_launch_sandbox(
            SandboxRole::Pm,
            &inputs,
            Some(&self.config),
            sandbox_opted_in(),
        )
        .expect("the cleanup never refuses a launch");
    }

    /// A 1.14.14 role record and a project file holding its one key.
    fn plant_project(&self, settings: &str) {
        write_text(
            &self.record(),
            &json!({"pm": {"sandbox": {"enabled": true}}}).to_string(),
        );
        write_text(&self.project_file(), settings);
    }
}

const PROJECT: &str = r#"{"sandbox": {"enabled": true}, "model": "opus"}"#;

fn write_text(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn write_json(path: &Path, value: &Value) {
    write_text(path, &serde_json::to_string_pretty(value).expect("json"));
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

fn sha(path: &Path) -> Vec<u8> {
    Sha256::digest(std::fs::read(path).expect("read")).to_vec()
}

fn tm_env_vars() -> Vec<Value> {
    TAG_ENV_VARS
        .iter()
        .map(|name| json!({"name": name, "mode": "deny"}))
        .collect()
}

/// The operator's own keys in tm's user tier.
fn operator_keys() -> Value {
    json!({
        "model": "opus",
        "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [
            {"type": "command", "command": "tm hook --pm-guard"}
        ]}]}
    })
}

/// tm's user tier as 1.14.15 left it: the operator's keys plus tm's values.
fn v1_14_15_user_tier() -> Value {
    let mut value = operator_keys();
    value["sandbox"] = json!({
        "credentials": {"envVars": tm_env_vars()},
        "network": {"allowedDomains": TAG_DOMAINS, "strictAllowlist": true}
    });
    value
}

/// tm's user tier as 1.14.14 left it: no `allowedDomains` beside the flag.
fn v1_14_14_user_tier() -> Value {
    let mut value = v1_14_15_user_tier();
    if let Some(network) = value
        .pointer_mut("/sandbox/network")
        .and_then(Value::as_object_mut)
    {
        network.remove("allowedDomains");
    }
    value
}

/// Make `dir` read-only; `false` on a root runner, which ignores the mode.
#[cfg(unix)]
fn read_only(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
    if std::fs::write(dir.join("probe"), b"x").is_ok() {
        eprintln!("skipped: this runner can write a read-only directory");
        return false;
    }
    true
}

#[cfg(unix)]
fn writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// #12077: the value set the cleanup matches is exactly what the two tags
/// wrote (`user_policy` at `sandbox_settings.rs:214-227` in 1.14.14 and
/// `:218-232` in 1.14.15; 1.14.15 added `allowedDomains`).
#[test]
fn the_user_tier_value_set_is_what_1_14_14_and_1_14_15_wrote_12077() {
    let ours = user_policy(SandboxRole::Pm).expect("the PM has a user tier");
    assert_eq!(
        ours,
        json!({"sandbox": {
            "network": {"strictAllowlist": true, "allowedDomains": TAG_DOMAINS},
            "credentials": {"envVars": tm_env_vars()}
        }})
    );
}

/// #12077: a user-tier key or entry equal to tm's value goes; the operator's
/// keys stay, and a container left empty goes with tm's entries.
#[test]
fn a_matching_user_tier_key_is_removed_12077() {
    for (tag, planted, count) in [
        ("1.14.15", v1_14_15_user_tier(), 13),
        ("1.14.14", v1_14_14_user_tier(), 12),
    ] {
        let fx = Fx::new();
        write_json(&fx.user_file(), &planted);
        let outcome = fx.clean().expect("cleanup");
        let UserCleanupOutcome::Cleaned { removed, kept } = outcome else {
            panic!("{tag}: expected Cleaned, got {outcome:?}");
        };
        assert_eq!(removed.len(), count, "{tag}: {removed:?}");
        assert!(
            removed
                .iter()
                .any(|k| k.key == "sandbox.network.strictAllowlist"),
            "{tag}: {removed:?}"
        );
        assert!(kept.is_empty(), "{tag}: {kept:?}");
        assert_eq!(read_json(&fx.user_file()), operator_keys(), "{tag}");
        let marker = read_json(&fx.user_marker());
        assert_eq!(marker["tier"], json!("user"), "{marker}");
        assert_eq!(
            marker["removed"].as_array().map(Vec::len),
            Some(count),
            "{marker}"
        );
    }
}

/// #12077: a value other than tm's stays and is reported in the marker; with
/// nothing of tm's the file is not rewritten.
#[test]
fn a_different_user_tier_value_stays_and_is_reported_12077() {
    let fx = Fx::new();
    let text = r#"{"sandbox":{"network":{"strictAllowlist":false,"allowedDomains":["github.com","example.com"]}},"model":"opus"}"#;
    write_text(&fx.user_file(), text);
    let outcome = fx.clean().expect("cleanup");
    let UserCleanupOutcome::Cleaned { removed, mut kept } = outcome else {
        panic!("expected Cleaned, got {outcome:?}");
    };
    assert!(removed.is_empty(), "{removed:?}");
    kept.sort();
    let want = [
        "sandbox.network.allowedDomains",
        "sandbox.network.strictAllowlist",
    ];
    assert_eq!(kept, want);
    assert_eq!(std::fs::read_to_string(fx.user_file()).expect("read"), text);
    let mut reported: Vec<String> = read_json(&fx.user_marker())["kept"]
        .as_array()
        .expect("kept list")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    reported.sort();
    assert_eq!(reported, want);

    // One key of tm's and one of the operator's: only tm's goes.
    let fx = Fx::new();
    let mut mixed = v1_14_15_user_tier();
    mixed["sandbox"]["network"]["strictAllowlist"] = json!(false);
    write_json(&fx.user_file(), &mixed);
    let outcome = fx.clean().expect("cleanup");
    assert!(
        matches!(&outcome, UserCleanupOutcome::Cleaned { kept, .. }
            if kept == &["sandbox.network.strictAllowlist".to_owned()]),
        "{outcome:?}"
    );
    let after = read_json(&fx.user_file());
    assert_eq!(
        after.pointer("/sandbox/network"),
        Some(&json!({"strictAllowlist": false})),
        "{after}"
    );
    assert!(after.pointer("/sandbox/credentials").is_none(), "{after}");
}

/// #12077: an `envVars` entry the operator added stays, in its place, and is
/// reported; tm's eleven entries go.
#[test]
fn a_user_added_env_vars_entry_stays_12077() {
    let fx = Fx::new();
    let mut planted = v1_14_15_user_tier();
    let mine = json!({"name": "MY_TOKEN", "mode": "deny"});
    if let Some(list) = planted
        .pointer_mut("/sandbox/credentials/envVars")
        .and_then(Value::as_array_mut)
    {
        list.insert(3, mine.clone());
    }
    write_json(&fx.user_file(), &planted);
    let outcome = fx.clean().expect("cleanup");
    let UserCleanupOutcome::Cleaned { removed, kept } = outcome else {
        panic!("expected Cleaned, got {outcome:?}");
    };
    assert_eq!(removed.len(), 13, "{removed:?}");
    assert_eq!(kept, ["sandbox.credentials.envVars[MY_TOKEN]"]);
    let after = read_json(&fx.user_file());
    assert_eq!(
        after.pointer("/sandbox/credentials/envVars"),
        Some(&json!([mine])),
        "{after}"
    );
    assert!(after.pointer("/sandbox/network").is_none(), "{after}");
    assert_eq!(after["model"], json!("opus"));
}

/// #12077 owner answer 4: a file that holds no tm key is never rewritten, in
/// either tier; the hash of each is unchanged after a full launch pass.
#[test]
#[serial_test::serial]
fn a_file_with_no_tm_key_is_byte_identical_in_both_tiers_12077() {
    let _off = EnvVarGuard::unset(SANDBOX_OPT_IN_ENV);
    let fx = Fx::new();
    // Unsorted, compact, and holding only values that are not tm's.
    fx.plant_project(r#"{"zeta":1,"sandbox":{"enabled":false},"alpha":{"b":2,"a":1}}"#);
    write_text(
        &fx.user_file(),
        r#"{"zeta":1,"sandbox":{"network":{"allowedDomains":["example.com"]}},"alpha":{"b":2}}"#,
    );
    let (project, user) = (sha(&fx.project_file()), sha(&fx.user_file()));
    fx.launch();
    assert_eq!(
        sha(&fx.project_file()),
        project,
        "the project file was rewritten"
    );
    assert_eq!(
        sha(&fx.user_file()),
        user,
        "the user-tier file was rewritten"
    );
    assert!(fx.project_marker().exists(), "the project tier ran");
    assert!(fx.user_marker().exists(), "the user tier ran");
}

/// #12077 owner answer 2: the role record is read by the project pass, then
/// deleted when the switch is off; kept when it is on, and kept when the
/// project pass failed, so the retry can still read it.
#[test]
#[serial_test::serial]
fn the_role_record_is_deleted_only_when_the_flag_is_off_12077() {
    {
        let _off = EnvVarGuard::unset(SANDBOX_OPT_IN_ENV);
        let fx = Fx::new();
        fx.plant_project(PROJECT);
        fx.launch();
        let after = read_json(&fx.project_file());
        assert!(
            after.pointer("/sandbox/enabled").is_none(),
            "the record was read before the delete: {after}"
        );
        assert_eq!(after["model"], json!("opus"));
        assert!(!fx.record().exists(), "flag off: the record is deleted");
    }
    {
        let _on = EnvVarGuard::set(SANDBOX_OPT_IN_ENV, "1");
        let fx = Fx::new();
        fx.plant_project(PROJECT);
        fx.launch();
        let after = read_json(&fx.project_file());
        assert!(after.pointer("/sandbox/enabled").is_none(), "{after}");
        assert!(fx.record().exists(), "flag on: the record is kept");
    }
    {
        let _off = EnvVarGuard::unset(SANDBOX_OPT_IN_ENV);
        let fx = Fx::new();
        fx.plant_project("{ not json");
        fx.launch();
        assert!(!fx.project_marker().exists());
        assert!(fx.record().exists(), "a failed pass keeps the record");
    }
}

/// #12077 Fail-Open Check, partial success: the user-tier rewrite fails while
/// the project tier finishes. The core call is an error naming the file; the
/// launch goes ahead; only the project marker is written. The next launch
/// leaves the project file alone and finishes the user tier.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_user_tier_write_failure_marks_only_the_project_tier_then_retries_12077() {
    let _off = EnvVarGuard::unset(SANDBOX_OPT_IN_ENV);
    let fx = Fx::new();
    fx.plant_project(PROJECT);
    write_json(&fx.user_file(), &v1_14_15_user_tier());
    let before = std::fs::read(fx.user_file()).expect("read");
    // The lock is taken, so the failure lands on the temp-file stage.
    write_text(
        &crate::core::settings_lock::lock_sidecar(&fx.user_file()),
        "",
    );
    if !read_only(&fx.config) {
        return;
    }
    let direct = fx.clean();
    fx.launch();
    writable(&fx.config);
    let err = direct.expect_err("a user-tier write failure is an error");
    assert!(matches!(err, SandboxCleanupError::Write { .. }), "{err}");
    assert!(
        err.to_string()
            .contains(&fx.user_file().display().to_string()),
        "{err}"
    );
    assert!(
        !fx.user_marker().exists(),
        "a failure must not finish the user tier"
    );
    assert_eq!(std::fs::read(fx.user_file()).expect("read"), before);
    assert!(fx.project_marker().exists(), "the project tier finished");

    // The operator re-adds a value after the project pass: never removed again.
    write_text(&fx.project_file(), PROJECT);
    fx.launch();
    assert_eq!(
        std::fs::read_to_string(fx.project_file()).expect("read"),
        PROJECT,
        "the finished project tier is not run twice"
    );
    assert_eq!(read_json(&fx.user_file()), operator_keys());
    assert!(
        fx.user_marker().exists(),
        "the retry finished the user tier"
    );
}

/// #12077 Fail-Open Check: a user-tier file that cannot be parsed is an error
/// naming it, not "no file"; no marker, the file untouched.
#[test]
fn a_user_tier_parse_failure_writes_no_marker_12077() {
    let fx = Fx::new();
    write_text(&fx.user_file(), "{ not json");
    let err = fx.clean().expect_err("a parse failure is an error");
    assert!(matches!(err, SandboxCleanupError::Read(_)), "{err}");
    assert!(
        err.to_string()
            .contains(&fx.user_file().display().to_string()),
        "{err}"
    );
    assert!(!fx.user_marker().exists());
    assert_eq!(
        std::fs::read_to_string(fx.user_file()).expect("read"),
        "{ not json"
    );
}

/// #12077: a symlinked user-tier file is skipped: the link stays a link, its
/// target is untouched, and no marker is written.
#[cfg(unix)]
#[test]
fn a_symlinked_user_tier_file_is_skipped_12077() {
    let fx = Fx::new();
    let target = fx.root.join("dotfiles-claude-settings.json");
    write_json(&target, &v1_14_15_user_tier());
    let before = sha(&target);
    std::os::unix::fs::symlink(&target, fx.user_file()).expect("symlink");
    let outcome = fx.clean().expect("cleanup");
    assert_eq!(
        outcome,
        UserCleanupOutcome::SymlinkedSettings(fx.user_file())
    );
    let meta = std::fs::symlink_metadata(fx.user_file()).expect("lstat");
    assert!(meta.file_type().is_symlink(), "the link is kept");
    assert_eq!(sha(&target), before, "the target is untouched");
    assert!(!fx.user_marker().exists(), "a skip is not a finish");
}

/// #12077: a missing user-tier file is not created; the tier is marked done
/// as absent, so a file the operator writes later is never cleaned.
#[test]
fn a_missing_user_tier_file_is_not_created_12077() {
    let fx = Fx::new();
    let outcome = fx.clean().expect("cleanup");
    assert_eq!(outcome, UserCleanupOutcome::NoSettingsFile);
    assert!(!fx.user_file().exists(), "no settings file is created");
    let marker = read_json(&fx.user_marker());
    assert_eq!(marker["tier"], json!("user"), "{marker}");
    assert_eq!(marker["settings"], json!("absent"), "{marker}");
    write_json(&fx.user_file(), &v1_14_15_user_tier());
    let before = sha(&fx.user_file());
    assert_eq!(fx.clean().expect("second"), UserCleanupOutcome::AlreadyDone);
    assert_eq!(sha(&fx.user_file()), before);
}

/// #12077: tm never wrote the sandbox into the operator's `~/.claude`, a
/// relative dir or a dir that does not exist, so none of them is read or
/// written.
#[test]
fn a_dir_tm_never_wrote_is_never_cleaned_12077() {
    let fx = Fx::new();
    let operators = fx.home.join(".claude");
    write_json(&operators.join("settings.json"), &v1_14_15_user_tier());
    let before = sha(&operators.join("settings.json"));
    let outcome = clean_tm_user_sandbox_keys_once(&operators, &fx.home).expect("cleanup");
    assert_eq!(outcome, UserCleanupOutcome::NotTmOwned(operators.clone()));
    assert_eq!(sha(&operators.join("settings.json")), before);
    assert!(!operators.join(USER_CLEANUP_MARKER_FILE).exists());
    let relative = Path::new("claude-config");
    assert_eq!(
        clean_tm_user_sandbox_keys_once(relative, &fx.home).expect("cleanup"),
        UserCleanupOutcome::NotTmOwned(relative.to_path_buf())
    );
    let gone = fx.root.join("no-such-config");
    assert_eq!(
        clean_tm_user_sandbox_keys_once(&gone, &fx.home).expect("cleanup"),
        UserCleanupOutcome::NoConfigDir
    );
    assert!(!gone.exists(), "the config dir is not created");
}

/// #12077 (PR #12133 round 1): an `envVars` entry with tm's name but another
/// mode is the operator's own value; it stays, and tm's ten exact entries go.
#[test]
fn an_env_var_with_tms_name_and_another_mode_stays_12077() {
    let fx = Fx::new();
    let mut planted = v1_14_15_user_tier();
    let mine = json!({"name": "ANTHROPIC_API_KEY", "mode": "allow"});
    if let Some(list) = planted
        .pointer_mut("/sandbox/credentials/envVars")
        .and_then(Value::as_array_mut)
    {
        list[0] = mine.clone();
    }
    write_json(&fx.user_file(), &planted);
    let outcome = fx.clean().expect("cleanup");
    let UserCleanupOutcome::Cleaned { removed, kept } = outcome else {
        panic!("expected Cleaned, got {outcome:?}");
    };
    assert_eq!(removed.len(), 12, "{removed:?}");
    assert_eq!(kept.len(), 1, "{kept:?}");
    let after = read_json(&fx.user_file());
    assert_eq!(
        after.pointer("/sandbox/credentials/envVars"),
        Some(&json!([mine])),
        "{after}"
    );
}

/// #12077 (PR #12133 round 1): `allowedDomains` goes only when equal to tm's
/// whole list. The tag list plus an entry, and a prefix of the tag list, are
/// the operator's lists: both stay whole, and the key is reported.
#[test]
fn an_allowed_domains_list_that_is_not_tms_whole_list_stays_12077() {
    let mut longer: Vec<&str> = TAG_DOMAINS.to_vec();
    longer.push("example.com");
    let prefix: Vec<&str> = TAG_DOMAINS[..5].to_vec();
    for (label, domains) in [("tag list plus one", longer), ("first five", prefix)] {
        let fx = Fx::new();
        let mut planted = v1_14_15_user_tier();
        planted["sandbox"]["network"]["allowedDomains"] = json!(domains);
        write_json(&fx.user_file(), &planted);
        let outcome = fx.clean().expect("cleanup");
        let UserCleanupOutcome::Cleaned { removed, kept } = outcome else {
            panic!("{label}: expected Cleaned, got {outcome:?}");
        };
        assert_eq!(removed.len(), 12, "{label}: {removed:?}");
        assert_eq!(kept, ["sandbox.network.allowedDomains"], "{label}");
        let after = read_json(&fx.user_file());
        assert_eq!(
            after.pointer("/sandbox/network"),
            Some(&json!({"allowedDomains": domains})),
            "{label}: {after}"
        );
    }
}

/// #12077 Fail-Open Check: the user-tier marker cannot be written. The call
/// is an error naming the marker, no marker exists, the file is untouched,
/// and the next run writes the marker. The file here holds nothing of tm's
/// (a prune that rewrote would need the same directory write the marker
/// does, so the marker failure cannot be isolated after a rewrite without a
/// seam).
///
/// Mutant: `write_marker(..)?` in `clean_tm_user_sandbox_keys_once` becomes
/// `let _ = write_marker(..)`; the call then returns `Ok(Cleaned)`.
#[cfg(unix)]
#[test]
fn a_user_tier_marker_write_failure_is_an_error_and_retries_12077() {
    let fx = Fx::new();
    write_json(&fx.user_file(), &operator_keys());
    let before = std::fs::read(fx.user_file()).expect("read");
    if !read_only(&fx.config) {
        return;
    }
    let first = fx.clean();
    writable(&fx.config);
    let err = first.expect_err("a marker write failure is an error");
    assert!(matches!(err, SandboxCleanupError::Marker { .. }), "{err}");
    assert!(
        err.to_string().contains(USER_CLEANUP_MARKER_FILE),
        "the error names the marker: {err}"
    );
    assert!(!fx.user_marker().exists(), "a failure must not finish");
    assert_eq!(std::fs::read(fx.user_file()).expect("read"), before);
    fx.clean().expect("the retry");
    assert!(fx.user_marker().exists(), "the retry wrote the marker");
}

/// #12077 Fail-Open Check: deleting the role record fails (the directory is
/// read-only). The launch warns, the record and the project marker stay, and
/// the next flag-off launch deletes the record.
///
/// Mutants: the `Err(e)` arm of `remove_file` in `delete_role_record` made
/// silent (`Err(_) => {}`) fails the warn assertion; the same arm also
/// removing the project marker (the retry's guard) fails the retry.
#[cfg(unix)]
#[test]
#[serial_test::serial]
fn a_role_record_delete_failure_warns_and_retries_12077() {
    use tracing_subscriber::layer::SubscriberExt;
    let fx = Fx::new();
    fx.plant_project(PROJECT);
    // An opted-in pass finishes the project tier and keeps the record.
    clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, true);
    assert!(fx.project_marker().exists() && fx.record().exists());
    let tm_dir = fx.ws.join(".trusty-mpm");
    if !read_only(&tm_dir) {
        return;
    }
    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(256);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    tracing::subscriber::with_default(subscriber, || {
        clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, false);
    });
    let (record, marker) = (fx.record().exists(), fx.project_marker().exists());
    writable(&tm_dir);
    let logged = buffer.tail(256).join("\n");
    assert!(
        logged.contains("deleting the sandbox role record failed"),
        "the failure must warn: {logged}"
    );
    assert!(record, "a failed delete leaves the record");
    assert!(marker, "a failed delete advances nothing");
    clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, false);
    assert!(!fx.record().exists(), "the next flag-off launch retries");
}

/// #12077 (PR #12133): a flag-off launch deletes the role record only when
/// every role it names is one the launching role shared it with under
/// 1.14.14/1.14.15. `tm fleet init` is an Architect launch, and a PM's record
/// in its directory stays byte-identical.
///
/// Mutants: `shares_record` returning `true` fails the Architect-over-PM row;
/// returning `false` fails the PM-and-agent row.
#[test]
fn a_launch_keeps_a_record_of_a_role_it_never_shared_12077() {
    let policy = json!({"sandbox": {"enabled": true}});
    let rows = [
        (SandboxRole::Architect, json!({"pm": policy}), false),
        (
            SandboxRole::Architect,
            json!({"architect": {"sandbox": {"enabled": false}}}),
            true,
        ),
        (
            SandboxRole::Pm,
            json!({"architect": {"sandbox": {"enabled": false}}}),
            false,
        ),
        (
            SandboxRole::Agent,
            json!({"pm": policy, "agent": policy}),
            true,
        ),
        (
            SandboxRole::Pm,
            json!({"pm": policy, "other": policy}),
            false,
        ),
        (SandboxRole::Pm, json!({}), false),
    ];
    for (role, record, deleted) in rows {
        let fx = Fx::new();
        let text = record.to_string();
        write_text(&fx.record(), &text);
        clean_tm_sandbox_keys_on_launch(&fx.ws, Some(&fx.config), &fx.home, role, false);
        assert!(fx.project_marker().exists(), "{role:?} {record}");
        if deleted {
            assert!(!fx.record().exists(), "{role:?} deletes {record}");
        } else {
            let after = std::fs::read_to_string(fx.record()).expect("kept");
            assert_eq!(after, text, "{role:?} keeps {record} as it was");
        }
    }
}

/// #12077 (PR #12133) Fail-Open Check: a role record that cannot be read
/// names no owner. A flag-off launch keeps it, warns naming it, and goes
/// ahead.
///
/// Mutants: the `Err` arm of `read_object` in `delete_role_record` falling
/// through to the delete fails the kept assertion; made silent, it fails the
/// warn assertion.
#[test]
#[serial_test::serial]
fn an_unreadable_role_record_is_kept_and_warns_12077() {
    use tracing_subscriber::layer::SubscriberExt;
    let fx = Fx::new();
    fx.plant_project(PROJECT);
    // An opted-in pass finishes the project tier and keeps the record.
    clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, true);
    assert!(fx.project_marker().exists());
    write_text(&fx.record(), "{ not json");
    crate::test_support::enable_event_capture();
    let buffer = trusty_common::log_buffer::LogBuffer::new(256);
    let subscriber = tracing_subscriber::registry().with(
        trusty_common::log_buffer::LogBufferLayer::new(buffer.clone()),
    );
    tracing::subscriber::with_default(subscriber, || {
        clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, false);
    });
    let logged = buffer.tail(256).join("\n");
    assert!(
        logged.contains("the sandbox role record cannot be read, so it is kept"),
        "the failure must warn: {logged}"
    );
    assert_eq!(
        std::fs::read_to_string(fx.record()).expect("kept"),
        "{ not json"
    );
}

// ── #12077: the `statusLine` tm 1.14.14 wrote into `~/.claude/settings.json` ─

/// The operator's user-tier settings file under the fixture home.
fn home_settings(fx: &Fx) -> PathBuf {
    fx.home.join(".claude").join("settings.json")
}

/// A user file holding operator keys in non-sorted order and `statusLine`.
fn user_with_statusline(command: &str) -> String {
    format!(
        "{{\n  \"theme\": \"dark\",\n  \"statusLine\": {{\"command\":\"{command}\",\"padding\":0,\"type\":\"command\"}},\n  \"alwaysThinkingEnabled\": true\n}}"
    )
}

/// [`user_with_statusline`] without the `statusLine` member.
const USER_WITHOUT_STATUSLINE: &str =
    "{\n  \"theme\": \"dark\",\n  \"alwaysThinkingEnabled\": true\n}";

/// #12077 (c, e): the launch pass removes the `statusLine` tm 1.14.14 wrote
/// into `~/.claude/settings.json`, keeps the operator's other keys in their
/// order, and does it once: a tm `statusLine` the operator puts back stays.
#[test]
fn tms_user_tier_statusline_is_removed_once_12077() {
    for config in [None, Some(())] {
        let fx = Fx::new();
        let config_dir = config.map(|()| fx.config.as_path());
        let tm = "/Users/user/.cargo/bin/tm statusline";
        write_text(&home_settings(&fx), &user_with_statusline(tm));
        clean_tm_sandbox_keys_on_launch(&fx.ws, config_dir, &fx.home, SandboxRole::Pm, false);
        assert_eq!(
            std::fs::read_to_string(home_settings(&fx)).expect("read"),
            USER_WITHOUT_STATUSLINE
        );
        write_text(&home_settings(&fx), &user_with_statusline(tm));
        let other_ws = fx.root.join("other-ws");
        std::fs::create_dir_all(&other_ws).expect("mkdir");
        clean_tm_sandbox_keys_on_launch(&other_ws, config_dir, &fx.home, SandboxRole::Pm, false);
        assert_eq!(
            std::fs::read_to_string(home_settings(&fx)).expect("read"),
            user_with_statusline(tm),
            "the user tier is cleaned once, not once per workspace"
        );
    }
}

/// #12077 (d): an operator's user-tier `statusLine` is never touched.
#[test]
fn an_operator_user_tier_statusline_is_never_touched_12077() {
    for command in [
        "bash /Users/user/.claude/statusline.sh",
        "npx ccusage statusline",
    ] {
        let fx = Fx::new();
        let text = user_with_statusline(command);
        write_text(&home_settings(&fx), &text);
        clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, false);
        assert_eq!(
            std::fs::read_to_string(home_settings(&fx)).expect("read"),
            text
        );
    }
}

/// #12077 (f), Fail-Open Check: a user-tier `statusLine` strip that cannot
/// write leaves the file intact and does not mark the step done, so the next
/// launch removes it.
#[cfg(unix)]
#[test]
fn a_user_tier_statusline_write_failure_retries_next_launch_12077() {
    let fx = Fx::new();
    let tm = "/Users/user/.cargo/bin/tm statusline";
    write_text(&home_settings(&fx), &user_with_statusline(tm));
    write_text(
        &crate::core::settings_lock::lock_sidecar(&home_settings(&fx)),
        "",
    );
    let claude = fx.home.join(".claude");
    if !read_only(&claude) {
        return;
    }
    clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, false);
    writable(&claude);
    assert_eq!(
        std::fs::read_to_string(home_settings(&fx)).expect("read"),
        user_with_statusline(tm)
    );
    clean_tm_sandbox_keys_on_launch(&fx.ws, None, &fx.home, SandboxRole::Pm, false);
    assert_eq!(
        std::fs::read_to_string(home_settings(&fx)).expect("read"),
        USER_WITHOUT_STATUSLINE
    );
}

/// #12077: with the user tier relocated (`CLAUDE_CONFIG_DIR`, pinned here as
/// the launch's config dir), the one-time strip targets the file the retired
/// writer wrote, `<config_dir>/settings.json`, once; the marker stays under
/// the home's tm state dir and names that file. tm's managed
/// `claude-config` keeps its seeded `statusLine`.
#[test]
fn a_relocated_user_tier_statusline_is_removed_once_12077() {
    let fx = Fx::new();
    let tm = "/Users/user/.cargo/bin/tm statusline";
    let relocated = fx.root.join("relocated-claude");
    let file = relocated.join("settings.json");
    write_text(&file, &user_with_statusline(tm));
    clean_tm_sandbox_keys_on_launch(&fx.ws, Some(&relocated), &fx.home, SandboxRole::Pm, false);
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        USER_WITHOUT_STATUSLINE
    );
    let marker = fx
        .home
        .join(".trusty-tools")
        .join("trusty-mpm")
        .join("launch-keys-cleanup.json");
    let body = std::fs::read_to_string(&marker).expect("the marker lives under the home");
    assert!(body.contains(&file.display().to_string()), "{body}");
    // Once: a tm `statusLine` the operator puts back stays.
    write_text(&file, &user_with_statusline(tm));
    let other_ws = fx.root.join("other-ws");
    std::fs::create_dir_all(&other_ws).expect("mkdir");
    clean_tm_sandbox_keys_on_launch(
        &other_ws,
        Some(&relocated),
        &fx.home,
        SandboxRole::Pm,
        false,
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("read"),
        user_with_statusline(tm)
    );

    // tm's managed tier is tm's own; its statusLine is intended and stays.
    let managed = crate::core::trusty_tools_config::managed_claude_config_dir_at(&fx.home);
    let managed_file = managed.join("settings.json");
    write_text(&managed_file, &user_with_statusline(tm));
    let third_ws = fx.root.join("third-ws");
    std::fs::create_dir_all(&third_ws).expect("mkdir");
    clean_tm_sandbox_keys_on_launch(&third_ws, Some(&managed), &fx.home, SandboxRole::Pm, false);
    assert_eq!(
        std::fs::read_to_string(&managed_file).expect("read"),
        user_with_statusline(tm)
    );
}

/// #13351: a sandboxed launch's #12077 pass never rewrites a user tier outside
/// the sandbox, and an unresolved sandbox rewrites none; one inside is cleaned.
///
/// Red before #13351 (revert `admitted` to always `true`): the live file's
/// tm `statusLine` was stripped, as the 2026-12-12 sandbox run did.
#[test]
fn a_sandboxed_launch_never_rewrites_a_live_user_tier_13351() {
    use crate::core::launch_home::SandboxScope;
    let fx = Fx::new();
    let tm = "/Users/user/.cargo/bin/tm statusline";
    let live_tmp = tempfile::tempdir().expect("tempdir");
    let live = std::fs::canonicalize(live_tmp.path())
        .expect("canonical")
        .join("claude-config");
    let live_file = live.join("settings.json");
    write_text(&live_file, &user_with_statusline(tm));
    let before = std::fs::read(&live_file).expect("read");
    let sandbox = SandboxScope::Root(fx.root.clone());
    for scope in [
        sandbox.clone(),
        SandboxScope::Unresolved("no data dir".to_owned()),
    ] {
        clean_tm_sandbox_keys_on_launch_scoped(
            &fx.ws,
            Some(&live),
            &fx.home,
            SandboxRole::Pm,
            false,
            &scope,
        );
        assert_eq!(
            std::fs::read(&live_file).expect("read"),
            before,
            "{scope:?}"
        );
    }
    // A user tier inside the sandbox is still the pass's to clean.
    let inside = fx.root.join("relocated-claude");
    let inside_file = inside.join("settings.json");
    write_text(&inside_file, &user_with_statusline(tm));
    clean_tm_sandbox_keys_on_launch_scoped(
        &fx.ws,
        Some(&inside),
        &fx.home,
        SandboxRole::Pm,
        false,
        &sandbox,
    );
    assert_eq!(
        std::fs::read_to_string(&inside_file).expect("read"),
        USER_WITHOUT_STATUSLINE
    );
}
