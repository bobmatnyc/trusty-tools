//! Unit tests for [`super`] (the console-facing MCP tool implementations).
//!
//! Why: split out of `mcp_console.rs` so the production module stays under
//! the 500-SLOC cap (mirrors `inproject.rs`/`inproject/tests.rs`); the tests
//! themselves are unchanged.
//! What: `config_read`/`config_write`/`apply_config_write` shape and merge
//! tests (including the #2196 `untracked_sync` cases), the
//! `console_metrics`/`supervisor_status` report-shape tests, and the #6288
//! published-metrics merge.
//! Test: this IS the test module.

use super::*;

fn state() -> Arc<DaemonState> {
    DaemonState::shared()
}

/// Why: `config_read` must always return the four-field shape including the
/// resolved absolute `workspace_root`, even on a fresh install (defaults).
/// Test: this test (reads the real/default config; asserts SHAPE, not values,
/// since the host may have a real config file).
#[tokio::test]
async fn config_read_returns_resolved_root() {
    let got = config_read().expect("config_read");
    assert!(
        got.get("workspace_root_template").is_some(),
        "must carry workspace_root_template key: {got}"
    );
    assert!(
        got["workspace_root"].is_string() && !got["workspace_root"].as_str().unwrap().is_empty(),
        "workspace_root must be a non-empty resolved path: {got}"
    );
    // #11821 P5: the install-paths view rides on every config_read.
    assert!(got["install_paths"].is_object(), "install_paths: {got}");
}

/// Why: `config_to_json` must surface the #2184 `github`/`projects` fields
/// so the Config tab can render/edit them without a separate round-trip.
/// Test: this test.
#[test]
fn config_to_json_includes_github_and_projects() {
    let config = TrustyToolsConfig {
        github: Some(trusty_tools_config::GithubConfig {
            config_dir: Some("/cfg/global".into()),
            token_env: None,
            account: None,
            host: None,
        }),
        projects: vec![trusty_tools_config::ProjectConfig {
            name: "widget".into(),
            repo_url: "https://github.com/acme/widget".into(),
            default_branch: None,
            stack_hint: None,
            tags: None,
            description: None,
            gh_user: None,
            gh_account: None,
            github: None,
            commit_name: Some("Bot".into()),
            commit_email: None,
            untracked_sync: None,
            worktree: None,
        }],
        ..Default::default()
    };
    let json = config_to_json(&config);
    assert_eq!(json["github"]["config_dir"], "/cfg/global");
    assert_eq!(json["projects"][0]["name"], "widget");
    assert_eq!(json["projects"][0]["commit_name"], "Bot");
}

// ── apply_config_write (#2184) — pure merge logic, no real config file I/O ──

fn project(name: &str) -> trusty_tools_config::ProjectConfig {
    trusty_tools_config::ProjectConfig {
        name: name.to_string(),
        repo_url: format!("https://github.com/acme/{name}"),
        default_branch: None,
        stack_hint: None,
        tags: None,
        description: None,
        gh_user: None,
        gh_account: None,
        github: None,
        commit_name: None,
        commit_email: None,
        untracked_sync: None,
        worktree: None,
    }
}

/// Why: the pre-#2184 top-level fields must still merge exactly as before
/// (no regression from the new params).
/// Test: this test.
#[test]
fn config_write_merges_top_level_fields() {
    let mut config = TrustyToolsConfig::default();
    apply_config_write(
        &mut config,
        Some("~/custom-projects"),
        Some(true),
        Some("opus"),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect("ok");
    assert_eq!(
        config.workspace_root_template.as_deref(),
        Some("~/custom-projects")
    );
    assert_eq!(config.auto_resume, Some(true));
    assert_eq!(config.default_model.as_deref(), Some("opus"));
    assert_eq!(config.github, None, "no github edit supplied");
}

/// Why: with no `project_name`, `github_*` fields must set the GLOBAL
/// `config.github` tier.
/// Test: this test.
#[test]
fn config_write_sets_global_github_binding() {
    let mut config = TrustyToolsConfig::default();
    apply_config_write(
        &mut config,
        None,
        None,
        None,
        None,
        Some("/cfg/global"),
        None,
        None,
        Some("github.example.com"),
        None,
        None,
        None,
        None,
    )
    .expect("ok");
    let gh = config.github.expect("global github set");
    assert_eq!(
        gh.config_dir.as_deref(),
        Some(std::path::Path::new("/cfg/global"))
    );
    assert_eq!(gh.host.as_deref(), Some("github.example.com"));
}

/// Why: with `project_name` set, `github_*`/`commit_*` fields must
/// overlay the MATCHING `config.projects` entry, not the global tier.
/// Test: this test.
#[test]
fn config_write_sets_project_github_and_commit_identity() {
    let mut config = TrustyToolsConfig {
        projects: vec![project("widget")],
        ..Default::default()
    };
    apply_config_write(
        &mut config,
        None,
        None,
        None,
        Some("widget"),
        Some("/cfg/widget"),
        None,
        Some("bob-work"),
        None,
        Some("Widget Bot"),
        Some("widget-bot@example.com"),
        None,
        None,
    )
    .expect("ok");
    assert_eq!(config.github, None, "global tier must be untouched");
    let entry = &config.projects[0];
    let gh = entry.github.as_ref().expect("project github set");
    assert_eq!(
        gh.config_dir.as_deref(),
        Some(std::path::Path::new("/cfg/widget"))
    );
    assert_eq!(gh.account.as_deref(), Some("bob-work"));
    assert_eq!(entry.commit_name.as_deref(), Some("Widget Bot"));
    assert_eq!(
        entry.commit_email.as_deref(),
        Some("widget-bot@example.com")
    );
}

/// Why: setting a project's identity for a `project_name` that is NOT
/// already declared in `config.projects` must error, never fabricate a
/// `ProjectConfig` with an empty `repo_url`.
/// Test: this test.
#[test]
fn config_write_project_not_found_errors() {
    let mut config = TrustyToolsConfig::default();
    let err = apply_config_write(
        &mut config,
        None,
        None,
        None,
        Some("does-not-exist"),
        Some("/cfg/x"),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap_err();
    assert!(err.contains("does-not-exist"), "err: {err}");
    assert!(err.contains("not found"), "err: {err}");
}

/// Why: `merge_github_config` must overlay only the SUPPLIED sub-fields,
/// preserving whatever was already set for the omitted ones — matching
/// the top-level "omitted fields unchanged" contract.
/// Test: this test.
#[test]
fn config_write_preserves_omitted_github_subfields() {
    let mut config = TrustyToolsConfig {
        github: Some(trusty_tools_config::GithubConfig {
            config_dir: Some("/cfg/original".into()),
            token_env: None,
            account: Some("original-account".into()),
            host: None,
        }),
        ..Default::default()
    };
    // Only update `host`; config_dir/account must survive untouched.
    apply_config_write(
        &mut config,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some("github.example.com"),
        None,
        None,
        None,
        None,
    )
    .expect("ok");
    let gh = config.github.expect("github still set");
    assert_eq!(
        gh.config_dir.as_deref(),
        Some(std::path::Path::new("/cfg/original"))
    );
    assert_eq!(gh.account.as_deref(), Some("original-account"));
    assert_eq!(gh.host.as_deref(), Some("github.example.com"));
}

/// Why: commit identity is project-scoped only (#2184) — supplying
/// `commit_name`/`commit_email` with no `project_name` must be rejected
/// rather than silently discarded or persisted somewhere unexpected.
/// Test: this test.
#[test]
fn config_write_global_commit_identity_rejected() {
    let mut config = TrustyToolsConfig::default();
    let err = apply_config_write(
        &mut config,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some("Global Bot"),
        None,
        None,
        None,
    )
    .unwrap_err();
    assert!(err.contains("project_name"), "err: {err}");
}

/// Why: the doc-referenced round-trip contract — every supplied field
/// makes it into the merged config and NOTHING supplied is silently
/// dropped. Exercises the full param list together (the shape
/// `config_write` itself passes through to `apply_config_write`).
/// Test: this test.
#[test]
fn config_write_merges_and_persists() {
    let mut config = TrustyToolsConfig {
        projects: vec![project("widget")],
        ..Default::default()
    };
    apply_config_write(
        &mut config,
        Some("~/custom-projects"),
        Some(false),
        Some("sonnet"),
        Some("widget"),
        Some("/cfg/widget"),
        Some("WIDGET_GH_TOKEN"),
        None,
        Some("github.example.com"),
        Some("Widget Bot"),
        Some("widget-bot@example.com"),
        None,
        None,
    )
    .expect("ok");
    assert_eq!(
        config.workspace_root_template.as_deref(),
        Some("~/custom-projects")
    );
    assert_eq!(config.auto_resume, Some(false));
    assert_eq!(config.default_model.as_deref(), Some("sonnet"));
    let entry = &config.projects[0];
    let gh = entry.github.as_ref().expect("project github set");
    assert_eq!(gh.token_env.as_deref(), Some("WIDGET_GH_TOKEN"));
    assert_eq!(gh.host.as_deref(), Some("github.example.com"));
    assert_eq!(entry.commit_name.as_deref(), Some("Widget Bot"));
}

/// Why (#2196): `config_to_json` must surface the global `untracked_sync`
/// section so the Config tab can render/edit it without a separate
/// round-trip.
/// Test: this test.
#[test]
fn config_to_json_includes_untracked_sync() {
    let config = TrustyToolsConfig {
        untracked_sync: Some(trusty_tools_config::UntrackedSyncConfig {
            patterns: Some(vec![".env".into(), ".env.*".into()]),
            enabled: Some(false),
        }),
        ..Default::default()
    };
    let json = config_to_json(&config);
    assert_eq!(json["untracked_sync"]["enabled"], false);
    assert_eq!(json["untracked_sync"]["patterns"][0], ".env");
}

/// Why (#2196): with no `project_name`, `untracked_sync_*` fields must
/// set the GLOBAL `config.untracked_sync` tier (mirrors
/// `config_write_sets_global_github_binding`).
/// Test: this test.
#[test]
fn config_write_sets_global_untracked_sync() {
    let mut config = TrustyToolsConfig::default();
    apply_config_write(
        &mut config,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(vec![".env".to_string(), ".env.local".to_string()]),
        Some(false),
    )
    .expect("ok");
    let cfg = config.untracked_sync.expect("global untracked_sync set");
    assert_eq!(
        cfg.patterns,
        Some(vec![".env".to_string(), ".env.local".to_string()])
    );
    assert_eq!(cfg.enabled, Some(false));
}

/// Why (#2196): with `project_name` set, `untracked_sync_*` fields must
/// overlay the MATCHING `config.projects` entry, not the global tier —
/// and omitted sub-fields (e.g. `enabled` here) must survive untouched.
/// Test: this test.
#[test]
fn config_write_sets_project_untracked_sync() {
    let mut config = TrustyToolsConfig {
        projects: vec![project("widget")],
        ..Default::default()
    };
    apply_config_write(
        &mut config,
        None,
        None,
        None,
        Some("widget"),
        None,
        None,
        None,
        None,
        None,
        None,
        Some(vec![".env.widget-only".to_string()]),
        None,
    )
    .expect("ok");
    assert_eq!(config.untracked_sync, None, "global tier must be untouched");
    let entry = &config.projects[0];
    let cfg = entry
        .untracked_sync
        .as_ref()
        .expect("project untracked_sync set");
    assert_eq!(cfg.patterns, Some(vec![".env.widget-only".to_string()]));
    assert_eq!(
        cfg.enabled, None,
        "enabled was not supplied; must stay None"
    );
}

/// Why: the console deserialises the report with `parse_report`; the tool must
/// return the exact `ConsoleMetricsReport` shape (service_id, status, and a
/// `metrics.fleet` object).
/// Test: this test.
// NOTE: `DaemonState::shared()` is a PROCESS-WIDE singleton, so other tests in
// this binary may have registered managed sessions before these run. The
// assertions below therefore check SHAPE and field TYPES, never exact fleet
// counts (which are non-deterministic across the shared test process).

#[tokio::test]
async fn console_metrics_report_has_expected_shape() {
    let report = console_metrics(&state()).await.expect("report");
    assert_eq!(report["service_id"], "trusty-mpm");
    assert_eq!(report["display_name"], "Trusty MPM");
    assert_eq!(report["metrics_schema_version"], METRICS_SCHEMA_VERSION);
    // Status is one of the coarse ServiceHealth variants.
    assert!(
        matches!(report["status"].as_str(), Some("ok") | Some("degraded")),
        "status must be ok|degraded: {report}"
    );
    assert!(
        report["metrics"]["fleet"].is_object(),
        "metrics.fleet must be an object: {report}"
    );
    assert!(
        report["metrics"]["fleet"]["total"].is_u64(),
        "metrics.fleet.total must be an integer: {report}"
    );
    assert!(
        report["metrics"]["auto_resume"].is_object(),
        "metrics.auto_resume must be an object: {report}"
    );
    // #6288: the report must always say where `fleet.run_stats` came from, so a
    // zero is never mistaken for "the supervisor swept and did nothing".
    assert!(
        matches!(
            report["metrics"]["supervisor_metrics"]["status"].as_str(),
            Some("current") | Some("stale") | Some("unavailable")
        ),
        "metrics.supervisor_metrics.status must name the read outcome: {report}"
    );
}

/// Why: the supervisor widget reads `fleet` counts and the auto-resume control
/// state from this object; both must be present and well-typed. #5208 added
/// `effective` — the field the Sessions tab actually renders — and `read_error`,
/// which makes an unreadable desired-state file report as unknown instead of as
/// a fabricated `false`.
/// Test: this test; the console-side mapping is `ui/src/autoResume.test.js`.
#[tokio::test]
async fn supervisor_status_reports_fleet_and_auto_resume() {
    let status = supervisor_status(&state()).await.expect("status");
    // Fleet counts must be present and integer-typed (exact values are
    // non-deterministic in the shared-singleton test process).
    assert!(status["fleet"]["active"].is_u64());
    assert!(status["fleet"]["stopped"].is_u64());
    assert!(status["fleet"]["total"].is_u64());

    let ar = &status["auto_resume"];
    assert!(ar["env"].is_boolean());
    assert!(ar["pending_restart"].is_boolean());
    assert_eq!(
        ar["pending_restart"], false,
        "#5208: the supervisor re-reads the file every sweep, so no toggle is \
         ever waiting on a restart"
    );

    // #5208: `desired` / `effective` are booleans when the file is readable and
    // BOTH null when it is not. They must never disagree about which it is —
    // that pairing is what lets the console show "unknown" rather than "off".
    assert!(
        ar.get("effective").is_some(),
        "effective must be on the wire"
    );
    assert!(
        ar.get("read_error").is_some(),
        "read_error must be on the wire"
    );
    if ar["read_error"].is_null() {
        assert!(
            ar["desired"].is_boolean(),
            "readable file → boolean desired"
        );
        assert!(
            ar["effective"].is_boolean(),
            "readable file → boolean effective"
        );
    } else {
        assert!(ar["read_error"].is_string());
        assert!(
            ar["desired"].is_null(),
            "unreadable file must not report false"
        );
        assert!(ar["effective"].is_null());
    }

    // #6288: `run_stats` comes from the supervisor's published file, so the
    // status of that read is on the wire beside the fleet counts.
    let sm = &status["supervisor_metrics"];
    assert!(
        sm.is_object(),
        "supervisor_metrics must be an object: {status}"
    );
    match sm["status"].as_str() {
        Some("current") | Some("stale") => {
            assert!(
                sm["age_secs"].is_i64(),
                "a snapshot read reports its age: {sm}"
            );
            assert!(sm["written_at"].is_string());
        }
        Some("unavailable") => {
            assert!(
                sm["reason"].is_string(),
                "an unavailable snapshot must say why, never report a bare zero: {sm}"
            );
        }
        other => panic!("unexpected supervisor_metrics.status {other:?}: {status}"),
    }
}

/// FAIL-OPEN CHECK (#6288): with no published snapshot, the daemon must leave
/// `run_stats` at its default AND say `unavailable` with a reason. Reporting the
/// zeroed counters silently is the exact defect this slice closes — an operator
/// cannot tell "the supervisor is not running" from "it swept and did nothing".
/// Test: this is the test.
#[test]
fn supervisor_metrics_merge_absent_file_is_unavailable_not_zero() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("supervisor-metrics.json");
    let mut fleet = FleetMetrics::default();

    let block = merge_supervisor_metrics(&mut fleet, &path, Utc::now());

    assert_eq!(block["status"], "unavailable");
    assert!(
        block["reason"].as_str().is_some_and(|r| !r.is_empty()),
        "the zero must arrive with a reason attached: {block}"
    );
    assert_eq!(
        fleet.run_stats,
        crate::supervisor::SupervisorRunStats::default(),
        "with no snapshot the counters stay at their default — the `status` \
         field is what stops that reading as a real zero"
    );
}

/// Why (#6288): a stopped supervisor's last file stays on disk. The daemon must
/// hand back its counters — they are the last real observation — while labelling
/// them `stale` so the console does not present them as live.
/// Test: this is the test.
#[test]
fn supervisor_metrics_merge_flags_a_stale_snapshot() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("supervisor-metrics.json");
    let mut published = FleetMetrics::default();
    published.run_stats.sweeps = 11;
    let interval = std::time::Duration::from_secs(30);
    let threshold = crate::supervisor::publish::stale_after_secs(interval);
    let written_at = Utc::now() - chrono::Duration::seconds(threshold + 30);
    crate::supervisor::publish::write_at(&path, &published, interval, written_at).expect("publish");

    let mut fleet = FleetMetrics::default();
    let block = merge_supervisor_metrics(&mut fleet, &path, Utc::now());

    assert_eq!(block["status"], "stale");
    assert!(block["age_secs"].as_i64().expect("age") > threshold);
    assert_eq!(
        block["stale_after_secs"].as_i64().expect("threshold"),
        threshold,
        "the block must report the window the verdict actually used: {block}"
    );
    assert_eq!(block["interval_secs"], 30);
    assert_eq!(
        fleet.run_stats.sweeps, 11,
        "a stale snapshot's counters are still merged — dropping them would \
         re-create the silent zero one layer out: {block}"
    );
}

/// Why (#8454 S2c): the console Config save re-serialises
/// [`TrustyToolsConfig`]; a `channels:` host ceiling it drops is data loss.
/// What: the `config_write` sequence (load, [`apply_config_write`], save)
/// against a temp `config.yaml`; the saved `channels` value, and (#13417)
/// the sibling `channel_router` value, must equal the originals.
/// Test: this is the test.
#[test]
fn config_save_preserves_channels_section() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("config.yaml");
    let original = "default_model: sonnet\nchannels:\n  version: 1\n  rate_limit: { limit: 50, \
                    window_secs: 60 }\n  slack:\n    enabled: true\n    connection: { bot_ref: \
                    slack, app_ref: slack-app }\n    projects: [/abs/proj]\n  gchat:\n    \
                    enabled: false\nchannel_router:\n  enabled: true\n  bindings:\n    - { \
                    provider: slack, match: dm, instance: izzie, allow_users: [UALLOWED] }\n";
    std::fs::write(&path, original).expect("write config");

    let mut config: TrustyToolsConfig = trusty_common::crate_config::load_at(&path)
        .expect("load")
        .expect("present");
    apply_config_write(
        &mut config,
        None,
        Some(true),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .expect("merge");
    trusty_common::crate_config::save_at(&path, &config).expect("save");

    let before: serde_yaml::Value = serde_yaml::from_str(original).expect("yaml");
    let saved_text = std::fs::read_to_string(&path).expect("read saved");
    let after: serde_yaml::Value = serde_yaml::from_str(&saved_text).expect("saved yaml");
    assert_eq!(
        after.get("channels"),
        before.get("channels"),
        "the console save must keep the channels section unchanged:\n{saved_text}"
    );
    // #13417: the channel router's sibling section survives the save too.
    assert!(
        before.get("channel_router").is_some(),
        "fixture lost its section"
    );
    assert_eq!(
        after.get("channel_router"),
        before.get("channel_router"),
        "the console save must keep the channel_router section unchanged:\n{saved_text}"
    );
    assert_eq!(after["auto_resume"], serde_yaml::Value::Bool(true));
}

/// Why (#8454 S2c, Q2): a config file with one ill-typed field parsed as all
/// defaults, so a console save overwrote the whole file, `channels:` included.
/// What: [`config_write_at`] over a file with `auto_resume: maybe` and a
/// `channels:` block must return an error and leave the file byte-for-byte
/// unchanged.
/// Test: this is the test.
#[test]
fn config_write_refuses_a_file_it_cannot_parse() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("config.yaml");
    let original = "auto_resume: maybe\ndefault_model: sonnet\nchannels:\n  version: 1\n  slack:\n    \
                    enabled: true\n    connection: { bot_ref: slack, app_ref: slack-app }\n    \
                    projects: [/abs/proj]\n";
    std::fs::write(&path, original).expect("write config");

    let result = config_write_at(&path, |config| {
        config.default_model = Some("opus".into());
        Ok(())
    });

    let after = std::fs::read(&path).expect("read config");
    assert!(
        result.is_err(),
        "a save over an unparseable file must be refused, got {result:?}"
    );
    assert_eq!(
        after,
        original.as_bytes(),
        "the refused save must leave the file unchanged:\n{}",
        String::from_utf8_lossy(&after)
    );
}

/// #13144: `config_write` with a blank `default_model` clears it to null.
///
/// Why: the tool's schema takes `default_model` as a string, so it had no way
/// to unset the field; restoring a changed value wrote `''`, which launch then
/// passed as `--model ""`.
/// What: for `""` and whitespace, [`config_write_at`] over a temp file holding
/// `default_model: opus` returns `default_model: null`, and the file reloads
/// with the field absent.
/// Test: this is the test.
#[test]
fn config_write_blank_default_model_clears_to_null_13144() {
    for blank in ["", "  \t"] {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let path = tmp.path().join("config.yaml");
        std::fs::write(&path, "default_model: opus\nauto_resume: true\n").expect("write config");

        let json = config_write_at(&path, |config| {
            apply_config_write(
                config,
                None,
                None,
                Some(blank),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            )
        })
        .expect("config_write_at");

        assert!(
            json["default_model"].is_null(),
            "blank {blank:?} must clear default_model to null, got {json}"
        );
        let reloaded: TrustyToolsConfig = trusty_common::crate_config::load_at(&path)
            .expect("load")
            .expect("present");
        assert_eq!(
            reloaded.default_model, None,
            "read-back of blank {blank:?} must be unset"
        );
        assert_eq!(
            reloaded.auto_resume,
            Some(true),
            "other fields must be kept"
        );
    }
}

/// Why (#8454 S2c): serde_yaml quotes the scalar it could not read, and
/// `log_drain.secrets` holds plaintext site tokens, so echoing the parse error
/// leaked a token to the MCP caller, the console log and agent transcripts.
/// What: [`config_write_at`] over a file whose `log_drain.secrets` is a scalar
/// canary must refuse, leave the file byte-for-byte unchanged, and keep the
/// canary out of the error string.
/// Test: this is the test.
#[test]
fn config_write_refusal_never_echoes_file_content() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let path = tmp.path().join("config.yaml");
    let original = "log_drain: { secrets: canary-ghp-123 }\nchannels:\n  version: 1\n  slack:\n    \
                    enabled: true\n    connection: { bot_ref: slack, app_ref: slack-app }\n    \
                    projects: [/abs/proj]\n";
    std::fs::write(&path, original).expect("write config");

    let result = config_write_at(&path, |config| {
        config.default_model = Some("opus".into());
        Ok(())
    });

    let after = std::fs::read(&path).expect("read config");
    assert_eq!(
        after,
        original.as_bytes(),
        "the refused save must leave the file unchanged:\n{}",
        String::from_utf8_lossy(&after)
    );
    let err = result.expect_err("a save over an unparseable file must be refused");
    assert!(
        !err.contains("canary-ghp-123"),
        "the refusal must not echo file content: {err}"
    );
    assert!(
        err.contains(&path.display().to_string()),
        "the refusal must name the config path: {err}"
    );
}

/// Why: #11821 P5 — on a broken `install.toml` the Config tab must show the
/// resolver's error, never the `$HOME` default paths.
/// Test: this test.
#[test]
fn install_paths_json_reports_a_broken_install_file() {
    let file = std::path::Path::new("/scratch/.trusty-tools/install.toml");
    let got = install_paths_to_json(Err(crate::test_support::broken_install_error()), Some(file));
    assert!(
        got["error"]
            .as_str()
            .is_some_and(|e| e.contains("install.toml")),
        "the error must name the install file: {got}"
    );
    assert!(got["projects_root"].is_null(), "no fallback root: {got}");
    assert!(got["config_dir"].is_null(), "no fallback config dir: {got}");
    assert_eq!(got["install_file"], file.to_string_lossy().as_ref());
}

/// Why: #11821 P5 — the Config tab shows each path with the rung that won.
/// Test: this test.
#[test]
fn install_paths_json_reports_paths_and_sources() {
    use trusty_common::install_paths::{
        InstallFile, InstallPaths, PathOverrides, write_install_file,
    };
    let home = tempfile::tempdir().expect("scratch home");
    let projects = home.path().join("moved-projects");
    let values = InstallFile {
        projects_root: Some(projects.clone()),
        ..InstallFile::default()
    };
    write_install_file(home.path(), &values).expect("write install.toml");
    let paths = InstallPaths::resolve_with(|_| None, home.path(), &PathOverrides::default());

    let got = install_paths_to_json(paths, None);

    assert!(got["error"].is_null(), "{got}");
    assert_eq!(
        got["projects_root"]["path"],
        projects.to_string_lossy().as_ref()
    );
    assert_eq!(got["projects_root"]["source"], "install-file");
    assert_eq!(
        got["config_dir"]["path"],
        home.path().to_string_lossy().as_ref()
    );
    assert_eq!(got["config_dir"]["source"], "default");
    assert!(got["install_file"].is_null(), "{got}");
}
