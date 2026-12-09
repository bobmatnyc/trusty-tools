//! Tests for the `claude_json_secrets` row and its `--fix` repair (#10041).
//!
//! Every config dir is a temp dir, every store is a `MemoryKeyStore` or a fake
//! over one, and every value is an obvious fake. No test reads the real
//! managed config dir or the real credential store.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use trusty_common::credentials::{KeyStore, KeyStoreError, MemoryKeyStore};

use super::super::doctor_claude_json_secrets_repair::{legacy_root_steps, repair_with_store};
use super::*;
use crate::core::doctor_repair::{RepairMode, StepStatus};

/// An obviously fake Slack bot token.
const FAKE_TOKEN: &str = "xoxb-10041-not-a-real-token";

/// A store whose every write fails.
struct RefusingStore(MemoryKeyStore);

impl KeyStore for RefusingStore {
    fn get(&self, provider: &str) -> Option<String> {
        self.0.get(provider)
    }
    fn set(&self, _provider: &str, _value: &str) -> Result<(), KeyStoreError> {
        Err(KeyStoreError::Io {
            path: PathBuf::from("store.toml"),
            source: std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        })
    }
    fn unset(&self, provider: &str) -> Result<(), KeyStoreError> {
        self.0.unset(provider)
    }
    fn list(&self) -> Vec<String> {
        self.0.list()
    }
}

/// A managed `.claude.json` with slack-mcp holding the fake token, plus an
/// unrelated top-level key and a non-credential env var.
fn config_with_token() -> Value {
    json!({
        "oauthAccount": { "emailAddress": "someone@example.invalid" },
        "mcpServers": {
            "slack-mcp": {
                "type": "stdio",
                "command": "slack-mcp",
                "args": [],
                "env": { "SLACK_BOT_TOKEN": FAKE_TOKEN, "RUST_LOG": "info" }
            },
            "trusty-search": { "type": "stdio", "command": "trusty-search", "args": ["serve"] }
        }
    })
}

/// Write `value` as `<dir>/.claude.json` at `mode`.
/// The dir is set to 0700, as launch leaves it (#11195); a test about the dir
/// mode loosens it afterwards.
fn write_config(dir: &Path, value: &Value, mode: u32) -> PathBuf {
    chmod(dir, 0o700);
    let path = dir.join(CLAUDE_JSON);
    std::fs::write(&path, serde_json::to_string_pretty(value).unwrap()).unwrap();
    chmod(&path, mode);
    path
}

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn clean_config() -> Value {
    json!({ "mcpServers": { "slack-mcp": { "type": "stdio", "command": "slack-mcp", "args": [] } } })
}

// #11195: a 0700 dir already keeps a wide file unreachable, so WARN.
#[test]
fn row_warns_on_mode_0644_inside_a_0700_dir() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o644);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(row.message.contains("0644"), "{}", row.message);
    assert!(row.message.contains("0700"), "{}", row.message);
}

#[test]
fn row_fails_on_mode_0644_when_the_dir_is_not_0700() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o644);
    chmod(dir.path(), 0o755);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Fail, "{}", row.message);
    assert!(row.message.contains("0644"), "{}", row.message);
    assert!(row.message.contains("0755"), "{}", row.message);
}

#[test]
fn row_passes_on_mode_0600() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o600);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
}

#[test]
fn row_fails_on_a_plaintext_credential() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &config_with_token(), 0o600);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Fail, "{}", row.message);
    assert!(
        row.message.contains("slack-mcp.SLACK_BOT_TOKEN"),
        "{}",
        row.message
    );
    assert!(
        !row.message.contains(FAKE_TOKEN),
        "value leaked: {}",
        row.message
    );
}

#[test]
fn row_is_unknown_on_malformed_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(CLAUDE_JSON);
    std::fs::write(&path, "{ not json").unwrap();
    chmod(&path, 0o600);
    chmod(dir.path(), 0o700);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Unknown, "{}", row.message);
}

#[test]
fn row_warns_on_a_wide_backup_inside_a_0700_dir() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o600);
    let bak = dir.path().join(".claude.json.bak");
    std::fs::write(&bak, "{}").unwrap();
    chmod(&bak, 0o644);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Warn, "{}", row.message);
    assert!(row.message.contains(".claude.json.bak"), "{}", row.message);
}

#[test]
fn scan_names_server_and_key_not_value() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &config_with_token(), 0o600);

    let finding = scan_claude_json(dir.path());

    assert_eq!(
        finding.migratable,
        vec![EnvCredential {
            server: "slack-mcp".into(),
            key: "SLACK_BOT_TOKEN".into()
        }]
    );
    assert!(finding.unmapped.is_empty());
    assert!(!format!("{finding:?}").contains(FAKE_TOKEN));
}

/// #10041 closure: no credential value in `.claude.json` after the fix, and
/// the server entry still launches the same command.
#[test]
fn fix_migrates_the_token_and_keeps_the_server_working() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), &config_with_token(), 0o644);
    let store = MemoryKeyStore::new();

    let steps = repair_with_store(dir.path(), RepairMode::Apply, &store);

    assert!(
        steps
            .iter()
            .all(|s| matches!(s.status, StepStatus::Applied { .. })),
        "{steps:?}"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains(FAKE_TOKEN), "the token is still in the file");
    let after: Value = serde_json::from_str(&text).unwrap();
    let slack = &after["mcpServers"]["slack-mcp"];
    assert_eq!(slack["command"], "slack-mcp");
    assert_eq!(slack["env"], json!({ "RUST_LOG": "info" }));
    assert_eq!(
        after["mcpServers"]["trusty-search"]["args"],
        json!(["serve"])
    );
    assert_eq!(
        after["oauthAccount"]["emailAddress"],
        "someone@example.invalid"
    );
    assert_eq!(store.get("slack").as_deref(), Some(FAKE_TOKEN));
    assert_eq!(mode(&path), 0o600);
    assert!(!format!("{steps:?}").contains(FAKE_TOKEN));
    assert_eq!(
        check_claude_json_secrets(Some(dir.path()), None).status,
        CheckStatus::Ok
    );
}

/// #10041 failure path: a store miss never strips the value, so the server
/// keeps its working token, and the file bytes do not change.
#[test]
fn fix_leaves_the_file_untouched_when_the_store_refuses() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), &config_with_token(), 0o600);
    let before = std::fs::read(&path).unwrap();
    let store = RefusingStore(MemoryKeyStore::new());

    let steps = repair_with_store(dir.path(), RepairMode::Apply, &store);

    assert!(
        steps
            .iter()
            .any(|s| matches!(s.status, StepStatus::Failed(_))),
        "{steps:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(!format!("{steps:?}").contains(FAKE_TOKEN));
}

/// #10041 failure path: a rewrite that cannot be published leaves the
/// original bytes, never a half-written `.claude.json`.
#[test]
fn fix_leaves_the_original_bytes_when_the_rewrite_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), &config_with_token(), 0o600);
    let before = std::fs::read(&path).unwrap();
    let store = MemoryKeyStore::new();
    // A read-only directory: the staging file beside the target cannot be made.
    chmod(dir.path(), 0o500);

    let steps = repair_with_store(dir.path(), RepairMode::Apply, &store);

    chmod(dir.path(), 0o700);
    let failed = steps
        .iter()
        .find_map(|s| match &s.status {
            StepStatus::Failed(why) => Some(why.clone()),
            _ => None,
        })
        .expect("the rewrite must fail");
    assert!(failed.contains("original is unchanged"), "{failed}");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name())
        .filter(|n| n != CLAUDE_JSON)
        .collect();
    assert!(leftovers.is_empty(), "staging litter: {leftovers:?}");
}

#[test]
fn fix_dry_run_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), &config_with_token(), 0o644);
    let before = std::fs::read(&path).unwrap();
    let store = MemoryKeyStore::new();

    let steps = repair_with_store(dir.path(), RepairMode::DryRun, &store);

    assert!(
        steps.iter().all(|s| s.status == StepStatus::Planned),
        "{steps:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(mode(&path), 0o644);
    assert!(store.list().is_empty());
}

#[test]
fn fix_tightens_a_wide_file_and_its_backups() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_config(dir.path(), &clean_config(), 0o644);
    let bak = dir.path().join(".claude.json.bak");
    std::fs::write(&bak, "{}").unwrap();
    chmod(&bak, 0o644);

    let steps = repair_with_store(dir.path(), RepairMode::Apply, &MemoryKeyStore::new());

    assert_eq!(steps.len(), 2, "{steps:?}");
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&bak), 0o600);
}

#[test]
fn fix_is_silent_on_a_clean_dir() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o600);

    let steps = repair_with_store(dir.path(), RepairMode::Apply, &MemoryKeyStore::new());

    assert!(steps.is_empty(), "{steps:?}");
}

/// #10041: a third-party server reads only its process env, so `--fix` must
/// never strip its credential — it is reported `Refused` and the file keeps it.
#[test]
fn fix_never_strips_a_third_party_servers_credential() {
    let dir = tempfile::tempdir().unwrap();
    let config = json!({
        "mcpServers": {
            "github": {
                "type": "stdio",
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"],
                "env": { "GITHUB_TOKEN": "ghp_10041notarealtoken" }
            }
        }
    });
    let path = write_config(dir.path(), &config, 0o600);
    let before = std::fs::read(&path).unwrap();
    let store = MemoryKeyStore::new();

    let finding = scan_claude_json(dir.path());
    let steps = repair_with_store(dir.path(), RepairMode::Apply, &store);

    assert_eq!(finding.third_party.len(), 1, "{finding:?}");
    assert!(finding.migratable.is_empty(), "{finding:?}");
    assert!(
        steps
            .iter()
            .any(|s| matches!(s.status, StepStatus::Refused(_))
                && s.what.contains("github.GITHUB_TOKEN")),
        "{steps:?}"
    );
    assert!(
        !steps
            .iter()
            .any(|s| matches!(s.status, StepStatus::Applied { .. })),
        "{steps:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(store.list().is_empty(), "the credential reached the store");
    assert!(!format!("{steps:?}").contains("ghp_10041notarealtoken"));
    let row = check_claude_json_secrets(Some(dir.path()), None);
    assert_eq!(row.status, CheckStatus::Fail, "{}", row.message);
    assert!(row.message.contains("does not read"), "{}", row.message);
}

/// #11195: a 0755 config dir exposes every file in it, so the row fails even
/// when `.claude.json` itself is 0600.
#[test]
fn row_fails_on_a_wide_config_dir() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o600);
    chmod(dir.path(), 0o755);

    let row = check_claude_json_secrets(Some(dir.path()), None);

    assert_eq!(row.status, CheckStatus::Fail, "{}", row.message);
    // #11195: the row names the directory and its actual mode.
    let named = format!("directory {} is mode 0755", dir.path().display());
    assert!(row.message.contains(&named), "{}", row.message);
}

/// #11195: `--fix` tightens a wide config dir to 0700.
#[test]
fn fix_tightens_a_wide_config_dir() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), &clean_config(), 0o600);
    chmod(dir.path(), 0o755);

    let steps = repair_with_store(dir.path(), RepairMode::Apply, &MemoryKeyStore::new());

    assert_eq!(mode(dir.path()), 0o700, "{steps:?}");
    assert!(
        steps
            .iter()
            .any(|s| s.path == dir.path() && matches!(s.status, StepStatus::Applied { .. })),
        "{steps:?}"
    );
}

/// A clean current root, plus a legacy root at `legacy_mode` holding a 0644
/// `.claude.json`. Returns the legacy root.
fn with_legacy_root(dir: &Path, legacy_mode: u32) -> PathBuf {
    let current = dir.join("current");
    std::fs::create_dir(&current).unwrap();
    write_config(&current, &clean_config(), 0o600);
    let legacy = dir.join("legacy").join("claude-config");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(legacy.join(CLAUDE_JSON), "{}").unwrap();
    chmod(&legacy.join(CLAUDE_JSON), 0o644);
    chmod(&legacy, legacy_mode);
    legacy
}

/// #11195 regression: a 0755 legacy root fails the row, naming path and mode.
#[test]
fn row_fails_on_a_wide_legacy_root() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = with_legacy_root(dir.path(), 0o755);

    let row = check_claude_json_secrets(Some(&dir.path().join("current")), Some(&legacy));

    assert_eq!(row.status, CheckStatus::Fail, "{}", row.message);
    let named = format!("{} is mode 0755, not 0700", legacy.display());
    assert!(row.message.contains(&named), "{}", row.message);
}

/// #11195: a 0700 legacy root is no finding.
#[test]
fn row_passes_a_0700_legacy_root() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = with_legacy_root(dir.path(), 0o700);

    let row = check_claude_json_secrets(Some(&dir.path().join("current")), Some(&legacy));

    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
}

/// #11195: a legacy root that does not exist is no finding.
#[test]
fn row_ignores_a_missing_legacy_root() {
    let dir = tempfile::tempdir().unwrap();
    let current = dir.path().join("current");
    std::fs::create_dir(&current).unwrap();
    write_config(&current, &clean_config(), 0o600);
    let missing = dir.path().join("no-such").join("claude-config");

    let row = check_claude_json_secrets(Some(&current), Some(&missing));

    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
}

/// #11195: `--fix` sets a 0755 legacy root to 0700 and leaves the files in it
/// alone — the root's mode is what keeps other users out.
#[test]
fn fix_tightens_a_wide_legacy_root() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = with_legacy_root(dir.path(), 0o755);

    let steps = legacy_root_steps(Some(&legacy), RepairMode::Apply);

    assert_eq!(mode(&legacy), 0o700, "{steps:?}");
    assert_eq!(steps.len(), 1, "{steps:?}");
    assert!(
        matches!(steps[0].status, StepStatus::Applied { .. }),
        "{steps:?}"
    );
    assert_eq!(mode(&legacy.join(CLAUDE_JSON)), 0o644, "no per-file chmod");
    let row = check_claude_json_secrets(Some(&dir.path().join("current")), Some(&legacy));
    assert_eq!(row.status, CheckStatus::Ok, "{}", row.message);
}

/// #11195: `--fix` plans nothing for a missing or already-0700 legacy root.
#[test]
fn fix_is_silent_on_a_missing_legacy_root() {
    let dir = tempfile::tempdir().unwrap();
    let tight = with_legacy_root(dir.path(), 0o700);
    let missing = dir.path().join("no-such");

    assert!(legacy_root_steps(Some(&missing), RepairMode::Apply).is_empty());
    assert!(legacy_root_steps(Some(&tight), RepairMode::Apply).is_empty());
    assert!(legacy_root_steps(None, RepairMode::Apply).is_empty());
}

/// #11195: a chmod that fails is a `Failed` step, never a silent pass.
#[test]
fn fix_reports_a_failed_root_chmod() {
    let dir = tempfile::tempdir().unwrap();
    let gone = dir.path().join("removed-before-the-fix");

    let step = roots::tighten_root(&gone, RepairMode::Apply);

    match &step.status {
        StepStatus::Failed(why) => assert!(why.contains("chmod failed"), "{why}"),
        other => panic!("expected Failed, got {other:?}"),
    }
}

/// #11195: the legacy root is `claude-config` under the framework root.
#[test]
fn legacy_root_is_claude_config_under_the_framework_root() {
    let base = tempfile::tempdir().unwrap();
    let fw = crate::core::paths::FrameworkPaths::under(base.path());

    let legacy = roots::legacy_claude_config_dir_in(&fw);

    assert_eq!(
        legacy,
        base.path().join(".trusty-mpm").join("claude-config")
    );
}
