//! The credential access audit trail over real sockets (#4567).
//!
//! A child of `server_tests`, so it shares that module's fixture: every path
//! is under a `TempDir`, including the audit log, and the backends are
//! in-memory. Each test names the acceptance criterion it proves.
//!
//! Test: itself.

use super::*;
use crate::server::audit::AuditSink;
use crate::store::INDEX_SUBDIR;

/// A value whose 8-character windows share nothing with the vault, key or
/// path text a record legitimately carries.
const FAKE_VALUE: &str = "FAKE-VALUE-q7Zx93LmWp2Rt8Kd";

fn audit_log(fx: &Fixture) -> &Path {
    &fx.settings.audit_log
}

/// Every record in the fixture's audit log, in order; none when it is absent.
fn records(fx: &Fixture) -> Vec<AuditRecord> {
    match std::fs::read_to_string(audit_log(fx)) {
        Ok(text) => text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => panic!("{e}"),
    }
}

/// The record's (method, decision, reason) triple.
fn shape(record: &AuditRecord) -> (AuditMethod, AuditDecision, Option<&str>) {
    (
        record.method,
        record.decision,
        record.reason.as_ref().map(AuditReason::as_str),
    )
}

/// Give the audit directory a mode the sink refuses, so no record can be
/// written. Returns the guard that restores 0700.
fn make_sink_unwritable(fx: &Fixture) -> RestoreMode {
    let dir = audit_log(fx).parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    set_mode(&dir, 0o755);
    RestoreMode(dir)
}

fn set_params(fx: &Fixture, vault: &str, key: &str) -> Value {
    json!({"project": fx.project(), "vault": vault, "key": key, "value": FAKE_VALUE})
}

fn target(fx: &Fixture, vault: &str, key: &str) -> Value {
    json!({"project": fx.project(), "vault": vault, "key": key})
}

/// Why: AC1 — the record holds typed fields only, so no value can reach the
/// audit file. Red when a record carries the value (proof A6).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_value_never_reaches_the_audit_file() {
    let fx = fixture();
    let server = fx.start().await;
    ok(call(
        &fx.settings.socket,
        method::SET,
        set_params(&fx, "trusty/acme/web", "API_KEY"),
    )
    .await);
    server.stop().await;

    let text = std::fs::read_to_string(audit_log(&fx)).unwrap();
    for start in 0..=FAKE_VALUE.len() - 8 {
        let window = &FAKE_VALUE[start..start + 8];
        assert!(!text.contains(window), "audit file carries {window:?}");
    }
    let all = records(&fx);
    assert_eq!(all.len(), 1);
    let record = &all[0];
    assert_eq!(record.stream, AuditStream::CredentialAccess);
    assert_eq!(
        shape(record),
        (AuditMethod::Set, AuditDecision::Allow, None)
    );
    assert_eq!(record.vault, Some(vault("trusty/acme/web")));
    assert_eq!(record.key, Some(key("API_KEY")));
    assert_eq!(record.backend, Some(BackendId::keychain()));
    assert!(record.project_root.as_ref().unwrap().ends_with("repo"));
    // #9070: the socket peer, this test process, as the kernel reported it.
    assert_eq!(record.caller_pid, Some(std::process::id()));
    assert!(record.ts > 0);
    assert!(text.contains(&format!("\"stream\":\"{AUDIT_STREAM}\"")));
}

/// Why: AC2 — set and delete leave exactly one record per call, allow or
/// deny; an out-of-scope set is one `vault_out_of_scope` deny and no write.
/// Red when the out-of-scope path writes no record (proof A1).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_set_and_delete_write_one_record_per_call() {
    let fx = fixture();
    let server = fx.start().await;
    let socket = &fx.settings.socket;
    let outside = call(
        socket,
        method::SET,
        set_params(&fx, "trusty/acme/other", "K"),
    )
    .await;
    assert_eq!(
        fixed_error(&outside, method::SET),
        ErrorKind::VaultOutOfScope
    );
    assert!(fx.keychain.is_empty(), "no backend write");
    ok(call(socket, method::SET, set_params(&fx, "trusty/acme/web", "K")).await);
    ok(call(socket, method::DELETE, target(&fx, "trusty/acme/web", "K")).await);
    let refused = call(
        socket,
        method::DELETE,
        target(&fx, "trusty/acme/other", "K"),
    )
    .await;
    assert_eq!(
        fixed_error(&refused, method::DELETE),
        ErrorKind::VaultOutOfScope
    );
    let malformed = call(socket, method::SET, json!({"project": fx.project()})).await;
    assert_eq!(
        fixed_error(&malformed, method::SET),
        ErrorKind::InvalidParams
    );
    server.stop().await;

    let all = records(&fx);
    let shapes: Vec<_> = all.iter().map(shape).collect();
    use AuditDecision::{Allow, Deny};
    assert_eq!(
        shapes,
        [
            (AuditMethod::Set, Deny, Some("vault_out_of_scope")),
            (AuditMethod::Set, Allow, None),
            (AuditMethod::Delete, Allow, None),
            (AuditMethod::Delete, Deny, Some("vault_out_of_scope")),
            (AuditMethod::Set, Deny, Some("invalid_params")),
        ]
    );
    assert_eq!(all[0].vault, Some(vault("trusty/acme/other")));
    assert_eq!((&all[4].vault, &all[4].key), (&None, &None));
}

/// Why: AC3 — copy leaves one record per key: allow when copied, deny with
/// its kind when it lands in `failed`; a refusal before the loop is one deny.
/// Red when the keys share one record (proof A5).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_copy_writes_one_record_per_key() {
    let fx = fixture();
    let web = vault("trusty/acme/web");
    for name in ["A", "B"] {
        fx.keychain
            .set(&web, &key(name), &SecretValue::new(FAKE_VALUE))
            .unwrap();
    }
    let server = fx.start().await;
    let socket = &fx.settings.socket;
    let out = ok(call(
        socket,
        method::COPY,
        json!({"project": fx.project(), "from_backend": "keychain", "to_backend": "spare",
               "keys": ["A", "MISSING", "B"]}),
    )
    .await);
    assert_eq!(out, json!({"copied": ["A", "B"], "failed": ["MISSING"]}));
    let same = call(
        socket,
        method::COPY,
        json!({"project": fx.project(), "from_backend": "spare", "to_backend": "spare"}),
    )
    .await;
    assert_eq!(fixed_error(&same, method::COPY), ErrorKind::SameBackend);
    server.stop().await;

    let all = records(&fx);
    let per_key: Vec<_> = all
        .iter()
        .map(|r| (r.key.as_ref().map(SecretKey::as_str), shape(r)))
        .collect();
    use AuditDecision::{Allow, Deny};
    assert_eq!(
        per_key,
        [
            (Some("A"), (AuditMethod::Copy, Allow, None)),
            (
                Some("MISSING"),
                (AuditMethod::Copy, Deny, Some("not_found"))
            ),
            (Some("B"), (AuditMethod::Copy, Allow, None)),
            (None, (AuditMethod::Copy, Deny, Some("same_backend"))),
        ]
    );
    assert_eq!(all[0].backend, Some(BackendId::new("spare").unwrap()));
    assert_eq!(all[0].vault, Some(web));
}

/// Why: AC4 — list is recorded only when denied; scopes and doctor never.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_list_records_only_denials_and_scopes_doctor_none() {
    let fx = fixture();
    let server = fx.start().await;
    let socket = &fx.settings.socket;
    let project = json!({"project": fx.project()});
    ok(call(socket, method::SCOPES, project.clone()).await);
    ok(call(socket, DOCTOR, project).await);
    ok(call(socket, DOCTOR, Value::Null).await);
    ok(call(
        socket,
        method::LIST,
        json!({"project": fx.project(), "vault": "trusty/acme/web"}),
    )
    .await);
    assert!(records(&fx).is_empty(), "allowed reads leave no record");
    let refused = call(
        socket,
        method::LIST,
        json!({"project": fx.project(), "vault": "trusty/elsewhere"}),
    )
    .await;
    assert_eq!(
        fixed_error(&refused, method::LIST),
        ErrorKind::VaultOutOfScope
    );
    server.stop().await;
    let all = records(&fx);
    assert_eq!(all.len(), 1);
    assert_eq!(
        shape(&all[0]),
        (
            AuditMethod::List,
            AuditDecision::Deny,
            Some("vault_out_of_scope")
        )
    );
    assert_eq!(all[0].key, None);
}

/// Serve `fx` until it exits idle, after `calls` run against it.
async fn serve_until_idle(fx: &Fixture, calls: &[(&'static str, Value)]) {
    let (_tx, rx) = oneshot::channel::<()>();
    // #10386: the fixture's state judges `set`/`delete` callers on a fake
    // process table, never the host's (which may run under Claude Code).
    let state = fx.state(fx.backends());
    let task = tokio::spawn(crate::server::router::serve_state(state, async move {
        let _ = rx.await;
    }));
    wait_serving(&fx.settings.socket).await;
    for (name, params) in calls {
        ok(call(&fx.settings.socket, name, params.clone()).await);
    }
    let exit = tokio::time::timeout(Duration::from_secs(15), task)
        .await
        .expect("server exits inside the bound")
        .unwrap()
        .unwrap();
    assert_eq!(exit, ServeExit::Idle);
    assert!(!fx.settings.socket.exists());
}

/// Why: AC5 — records are written before the reply, so they survive the
/// on-demand server's idle exit; a second instance appends, never truncates.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_records_survive_idle_exit_and_a_second_instance_appends() {
    use std::os::unix::fs::PermissionsExt;
    let fx = fixture_with_idle(Duration::from_secs(1));
    serve_until_idle(
        &fx,
        &[(method::SET, set_params(&fx, "trusty/acme/web", "K"))],
    )
    .await;
    let first = std::fs::read_to_string(audit_log(&fx)).unwrap();
    assert_eq!(records(&fx).len(), 1);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode(audit_log(&fx)), 0o600);
    assert_eq!(mode(audit_log(&fx).parent().unwrap()), 0o700);

    serve_until_idle(
        &fx,
        &[(method::DELETE, target(&fx, "trusty/acme/web", "K"))],
    )
    .await;
    let second = std::fs::read_to_string(audit_log(&fx)).unwrap();
    assert!(
        second.starts_with(&first),
        "the first instance's record kept"
    );
    let methods: Vec<_> = records(&fx).iter().map(|r| r.method).collect();
    assert_eq!(methods, [AuditMethod::Set, AuditMethod::Delete]);
}

/// Why: AC5 — the sink creates 0600 in 0700 and refuses a symlink, a wrong
/// mode, or a wrong file type, as the #9326 file backend does.
/// Test: itself.
#[test]
fn audit_sink_creates_0600_in_0700_and_refuses_a_wrong_mode() {
    let tmp = TempDir::new().unwrap();
    let log = tmp.path().join("a").join("b").join("audit.jsonl");
    let sink = AuditSink::new(log.clone(), DEFAULT_AUDIT_MAX_BYTES);
    let record = AuditRecord::new(1, AuditMethod::Set, None);
    sink.open().unwrap().append(&record).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&log), 0o600);
        assert_eq!(mode(log.parent().unwrap()), 0o700);
    }

    set_mode(&log, 0o644);
    let refused = sink.open().unwrap_err();
    assert!(
        matches!(refused, SecretsError::StorageRefused { .. }),
        "{refused:?}"
    );
    set_mode(&log, 0o600);

    let elsewhere = tmp.path().join("elsewhere.jsonl");
    std::fs::write(&elsewhere, "").unwrap();
    set_mode(&elsewhere, 0o600);
    std::fs::remove_file(&log).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &log).unwrap();
    let refused = sink.open().unwrap_err();
    assert!(
        matches!(refused, SecretsError::StorageRefused { .. }),
        "{refused:?}"
    );
    assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "");
}

/// Why: AC5 — nothing is resident to rotate on a timer, so the cap is
/// applied when the log is opened; an open below the cap never truncates.
/// Test: itself.
#[test]
fn audit_sink_rotates_at_open_and_never_truncates() {
    let tmp = TempDir::new().unwrap();
    let log = tmp.path().join("audit").join("audit.jsonl");
    let record = AuditRecord::new(1, AuditMethod::Delete, Some(ErrorKind::NotFound));
    let line = serde_json::to_vec(&record).unwrap().len() as u64 + 1;
    let sink = AuditSink::new(log.clone(), line * 3);
    for _ in 0..3 {
        sink.open().unwrap().append(&record).unwrap();
    }
    let full = std::fs::read_to_string(&log).unwrap();
    assert_eq!(full.lines().count(), 3, "no open below the cap truncated");

    sink.open().unwrap().append(&record).unwrap();
    let rotated = log.with_file_name("audit.jsonl.1");
    assert_eq!(std::fs::read_to_string(&rotated).unwrap(), full);
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
}

/// Why: AC6, allow arm — fail-closed: with the sink unwritable, an allowed
/// set, delete or copy returns `audit_unavailable` and changes no backend.
/// Red when an allowed set proceeds without its record (proof A2).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_unwritable_sink_refuses_an_allowed_set_before_the_backend() {
    let fx = fixture();
    let web = vault("trusty/acme/web");
    fx.keychain
        .set(&web, &key("KEEP"), &SecretValue::new(FAKE_VALUE))
        .unwrap();
    let _restore = make_sink_unwritable(&fx);
    let server = fx.start().await;
    let socket = &fx.settings.socket;
    let set = call(
        socket,
        method::SET,
        set_params(&fx, "trusty/acme/web", "NEW"),
    )
    .await;
    assert_eq!(fixed_error(&set, method::SET), ErrorKind::AuditUnavailable);
    let text = wire(&set);
    assert!(
        !text.contains(FAKE_VALUE) && !text.contains("audit.jsonl"),
        "{text}"
    );
    assert!(fx.keychain.get(&web, &key("NEW")).unwrap().is_none());
    let delete = call(
        socket,
        method::DELETE,
        target(&fx, "trusty/acme/web", "KEEP"),
    )
    .await;
    assert_eq!(
        fixed_error(&delete, method::DELETE),
        ErrorKind::AuditUnavailable
    );
    assert!(fx.keychain.get(&web, &key("KEEP")).unwrap().is_some());
    let copy = call(
        socket,
        method::COPY,
        json!({"project": fx.project(), "from_backend": "keychain", "to_backend": "spare",
               "keys": ["KEEP"]}),
    )
    .await;
    assert_eq!(
        fixed_error(&copy, method::COPY),
        ErrorKind::AuditUnavailable
    );
    assert!(fx.spare.is_empty());
    server.stop().await;
    assert_eq!(ErrorKind::AuditUnavailable.code(), -32072);
    assert_eq!(ErrorKind::AuditUnavailable.as_str(), "audit_unavailable");
}

/// Why: AC6, deny arm — best-effort: with the sink unwritable, a refusal is
/// still answered with its own kind, never `audit_unavailable`.
/// Red when a deny-path audit failure fails the reply (proof A3).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_unwritable_sink_still_returns_the_deny_reply() {
    let fx = fixture();
    let _restore = make_sink_unwritable(&fx);
    let server = fx.start().await;
    let socket = &fx.settings.socket;
    let cases = [
        (
            method::SET,
            set_params(&fx, "trusty/acme/other", "K"),
            ErrorKind::VaultOutOfScope,
        ),
        (
            method::DELETE,
            json!({"project": fx.project()}),
            ErrorKind::InvalidParams,
        ),
        (
            method::LIST,
            json!({"project": fx.project(), "vault": "trusty/elsewhere"}),
            ErrorKind::VaultOutOfScope,
        ),
        (
            method::COPY,
            json!({"project": fx.project(), "from_backend": "spare", "to_backend": "spare"}),
            ErrorKind::SameBackend,
        ),
    ];
    for (name, params, expected) in cases {
        let response = call(socket, name, params).await;
        assert_eq!(fixed_error(&response, name), expected, "{name}");
    }
    assert!(fx.keychain.is_empty());
    server.stop().await;
}

/// Why: AC7 — only the untracked machine config suppresses the audit; then
/// no write is attempted, so an unwritable sink cannot refuse a set.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_machine_suppression_lets_set_succeed_with_an_unwritable_sink() {
    let fx = fixture();
    std::fs::write(
        &fx.settings.machine_config,
        "secrets:\n  default_backend: keychain\n  audit: false\n",
    )
    .unwrap();
    let _restore = make_sink_unwritable(&fx);
    let server = fx.start().await;
    ok(call(
        &fx.settings.socket,
        method::SET,
        set_params(&fx, "trusty/acme/web", "K"),
    )
    .await);
    server.stop().await;
    assert_eq!(fx.keychain.len(), 1);
    assert!(!audit_log(&fx).exists(), "no write was attempted");
}

/// Why: AC7 — a tracked project config may not suppress the audit. It is
/// refused (the #9326 `tracked_backend_refused` precedent) and the refusal
/// is itself recorded. Red when the tracked key suppresses (proof A4).
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_tracked_project_config_cannot_suppress_the_audit() {
    let fx = fixture();
    let config = fx.repo.join(PROJECT_CONFIG_SUBPATH);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "secrets:\n  audit: false\n").unwrap();
    let server = fx.start().await;
    let set = call(
        &fx.settings.socket,
        method::SET,
        set_params(&fx, "trusty/acme/web", "K"),
    )
    .await;
    assert_eq!(
        fixed_error(&set, method::SET),
        ErrorKind::TrackedAuditRefused
    );
    assert!(wire(&set).contains("secrets.audit"));
    server.stop().await;
    assert!(fx.keychain.is_empty());
    let all = records(&fx);
    assert_eq!(all.len(), 1, "the audit was still written");
    assert_eq!(
        shape(&all[0]),
        (
            AuditMethod::Set,
            AuditDecision::Deny,
            Some("tracked_audit_refused")
        )
    );
    assert_eq!(ErrorKind::TrackedAuditRefused.code(), -32073);
}

/// Why: AC8 — the #9326 refusals are deny records: `storage_refused` from the
/// file backend's checks, and `tracked_backend_refused` on a Keychain build.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audit_storage_and_tracked_backend_refusals_are_deny_records() {
    let fx = fixture();
    std::fs::write(
        &fx.settings.machine_config,
        "secrets:\n  default_backend: file\n",
    )
    .unwrap();
    let (factory, file) = with_file_backend(&fx);
    std::fs::create_dir_all(file.root()).unwrap();
    set_mode(file.root(), 0o755);
    let _restore = RestoreMode(file.root().to_path_buf());
    let server = fx.start_with(factory).await;
    let set = call(
        &fx.settings.socket,
        method::SET,
        set_params(&fx, "trusty/acme/web", "K"),
    )
    .await;
    assert_eq!(fixed_error(&set, method::SET), ErrorKind::StorageRefused);

    let config = fx.repo.join(PROJECT_CONFIG_SUBPATH);
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "secrets:\n  backend: file\n").unwrap();
    let tracked = call(
        &fx.settings.socket,
        method::DELETE,
        target(&fx, "trusty/acme/web", "K"),
    )
    .await;
    server.stop().await;

    let all = records(&fx);
    assert_eq!(
        shape(&all[0]),
        (
            AuditMethod::Set,
            AuditDecision::Deny,
            Some("storage_refused")
        )
    );
    assert_eq!(all[0].backend, Some(BackendId::file()));
    if cfg!(target_os = "macos") {
        assert_eq!(
            fixed_error(&tracked, method::DELETE),
            ErrorKind::TrackedBackendRefused
        );
        assert_eq!(
            shape(&all[1]),
            (
                AuditMethod::Delete,
                AuditDecision::Deny,
                Some("tracked_backend_refused")
            )
        );
    }
    assert_eq!(all.len(), 2);
}

/// Why: AC9 — S8 fills `caller_pid`, and a newer server may write a reason
/// or method this build does not know; both must round-trip.
/// Test: itself.
#[test]
fn audit_record_round_trips_a_pid_and_an_unknown_reason() {
    let record = AuditRecord::new(7, AuditMethod::Set, None).with_caller_pid(Some(4242));
    let back: AuditRecord = serde_json::from_str(&serde_json::to_string(&record).unwrap()).unwrap();
    assert_eq!(back, record);
    assert_eq!(back.caller_pid, Some(4242));

    let newer = r#"{"ts":9,"stream":"credential_access","method":"secrets.rotate",
        "decision":"deny","reason":"a_newer_kind","caller_pid":17,"extra":true}"#;
    let read: AuditRecord = serde_json::from_str(newer).unwrap();
    assert_eq!(read.method, AuditMethod::Other);
    assert_eq!(read.reason.as_ref().unwrap().as_str(), "a_newer_kind");
    assert_eq!(read.reason.as_ref().unwrap().kind(), None);
    assert_eq!(read.vault, None);
    let again: Value = serde_json::to_value(&read).unwrap();
    assert_eq!(again["reason"], "a_newer_kind");
    assert_eq!(again["caller_pid"], 17);

    let known = AuditReason::from(ErrorKind::VaultOutOfScope);
    assert_eq!(known.kind(), Some(ErrorKind::VaultOutOfScope));
    for (method_name, audited) in [
        (method::SET, AuditMethod::Set),
        (method::DELETE, AuditMethod::Delete),
        (method::COPY, AuditMethod::Copy),
        (method::LIST, AuditMethod::List),
    ] {
        assert_eq!(serde_json::to_value(audited).unwrap(), method_name);
    }
}

/// Why: #9070 slice 3 — a flag-set record says which value was asked for
/// and whether the caller had an agent ancestor; a record written before
/// those fields existed still decodes, with both `None`.
/// Test: itself.
#[test]
fn audit_flag_record_round_trips_and_an_older_record_decodes() {
    let mut record = AuditRecord::new(7, AuditMethod::SetAgentsMayUse, None);
    record.agents_allowed = Some(true);
    record.agent_parent = Some(false);
    let text = serde_json::to_string(&record).unwrap();
    let back: AuditRecord = serde_json::from_str(&text).unwrap();
    assert_eq!(back, record);
    let wire: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(wire["method"], method::SET_AGENTS_MAY_USE);
    assert_eq!(wire["agents_allowed"], true);
    assert_eq!(wire["agent_parent"], false);

    let older = r#"{"ts":9,"stream":"credential_access","method":"secrets.grant",
        "decision":"allow","caller_pid":17}"#;
    let read: AuditRecord = serde_json::from_str(older).unwrap();
    assert_eq!(read.method, AuditMethod::Grant);
    assert_eq!((read.agents_allowed, read.agent_parent), (None, None));
}

/// Why: AC5 — the default audit log is
/// `~/.trusty-tools/trusty-secrets/audit/audit.jsonl`, and a redirected index
/// takes the audit log with it out of `$HOME`.
/// Test: itself.
#[test]
fn settings_audit_log_defaults_beside_the_index() {
    let home = PathBuf::from("/home/u");
    assert_eq!(
        settings::audit_log_beside(&home.join(INDEX_SUBDIR)),
        home.join(AUDIT_LOG_SUBPATH)
    );
    let parsed = parse_settings(
        ["serve", "--index-dir", "/x/index"].map(std::ffi::OsString::from),
        |_| None,
    )
    .unwrap();
    assert_eq!(parsed.audit_log, PathBuf::from("/x/audit/audit.jsonl"));
    assert_eq!(parsed.audit_max_bytes, DEFAULT_AUDIT_MAX_BYTES);
}

/// Why: F3 of the #4567 review, DOC-45 C-7.12 — the on-demand client passes
/// the caller's environment through, so no environment variable may move the
/// audit trail into a project tree: neither `TRUSTY_SECRETS_AUDIT_LOG` nor
/// `TRUSTY_SECRETS_INDEX_DIR`. Only the `--index-dir` flag moves it.
/// Red when `from_args` places the log beside an index taken from the
/// environment.
/// Test: itself.
#[test]
fn settings_ignore_an_audit_log_environment_variable() {
    let Some(home) = dirs::home_dir() else {
        return;
    };
    let env = |name: &str| match name {
        "TRUSTY_SECRETS_AUDIT_LOG" => Some("/repo/checkout/audit.jsonl".to_string()),
        INDEX_DIR_ENV => Some("/repo/checkout/index".to_string()),
        SOCKET_ENV => Some("/x/s.sock".to_string()),
        _ => None,
    };
    let parsed = parse_settings(["serve"].map(std::ffi::OsString::from), env).unwrap();
    assert_eq!(parsed.index_root, PathBuf::from("/repo/checkout/index"));
    assert_eq!(parsed.audit_log, home.join(AUDIT_LOG_SUBPATH));
}

/// Why: F4 of the #4567 review — a write cut short leaves a line with no
/// `\n`; the next record must start on its own line and parse.
/// Red when `open` does not end the torn line.
/// Test: itself.
#[test]
fn audit_sink_ends_a_torn_line_before_the_next_record() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("audit");
    std::fs::create_dir(&dir).unwrap();
    set_mode(&dir, 0o700);
    let log = dir.join("audit.jsonl");
    std::fs::write(&log, "{\"ts\":1,\"stream\":\"credential_acc").unwrap();
    set_mode(&log, 0o600);
    let sink = AuditSink::new(log.clone(), DEFAULT_AUDIT_MAX_BYTES);
    let record = AuditRecord::new(2, AuditMethod::Set, None);
    sink.open().unwrap().append(&record).unwrap();
    let text = std::fs::read_to_string(&log).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text:?}");
    let parsed: AuditRecord = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(parsed, record);
    // A log already ending in `\n` gets no extra blank line.
    sink.open().unwrap().append(&record).unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 3);
}

/// A Keychain stand-in whose value calls block until the test drops the
/// sender [`HungValues::new`] returns, as a call waiting on an unanswered
/// access prompt does (#11215). Control items answer at once.
#[derive(Debug)]
struct HungValues {
    inner: MemoryBackend,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl HungValues {
    fn new() -> (Arc<Self>, std::sync::mpsc::Sender<()>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let backend = Self {
            inner: MemoryBackend::new(),
            release: std::sync::Mutex::new(rx),
        };
        (Arc::new(backend), tx)
    }

    fn hang(&self) {
        if let Ok(rx) = self.release.lock() {
            let _ = rx.recv();
        }
    }
}

impl SecretBackend for HungValues {
    fn id(&self) -> BackendId {
        BackendId::from_static(BackendId::KEYCHAIN)
    }
    fn capabilities(&self) -> crate::store::Capabilities {
        self.inner.capabilities()
    }
    fn get(&self, vault: &VaultName, key: &SecretKey) -> Result<Option<SecretValue>, SecretsError> {
        self.hang();
        self.inner.get(vault, key)
    }
    fn set(
        &self,
        vault: &VaultName,
        key: &SecretKey,
        value: &SecretValue,
    ) -> Result<(), SecretsError> {
        self.hang();
        self.inner.set(vault, key, value)
    }
    fn delete(&self, vault: &VaultName, key: &SecretKey) -> Result<bool, SecretsError> {
        self.hang();
        self.inner.delete(vault, key)
    }
    fn holds_agent_controls(&self) -> bool {
        self.inner.holds_agent_controls()
    }
    fn control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
    ) -> Result<bool, SecretsError> {
        self.inner.control_item(item, vault, key)
    }
    fn set_control_item(
        &self,
        item: ControlItem,
        vault: &VaultName,
        key: Option<&SecretKey>,
        allowed: bool,
    ) -> Result<(), SecretsError> {
        self.inner.set_control_item(item, vault, key, allowed)
    }
}

/// The time limit [`HungValues`] runs under in the #11215 reply-shape tests.
const HUNG_LIMIT: Duration = Duration::from_millis(300);

// See #11609: the at-once refusal is bounded against the hang, not against
// ordinary I/O latency. A 300 ms hang left no room: a loaded host spent
// 437 ms on the socket round trip alone. With a 2 s hang the bound is 1 s,
// so it sits 1 s above the slowest round trip seen (437 ms) and 1 s below
// the wait a broken refusal would add, which is the full 2 s.
/// The time limit the refusal test runs the hung Keychain under.
const REFUSAL_HANG: Duration = Duration::from_secs(2);
/// The most the at-once refusal may take: half the hang.
const REFUSAL_BOUND: Duration = Duration::from_secs(1);

/// Why: #11215 — the first call on a fresh server timed out on the Keychain
/// and every retry failed at once, yet the reply was a bare
/// `backend_timeout` and the audit row held no wait, so neither the caller
/// nor the log could tell a call that waited out its limit from one refused
/// because an earlier call still hangs.
/// What: behind the real [`TimeLimited`] wrapper, (a) the first `set` waits
/// its limit; its reply names the Keychain, the seconds waited and the
/// recovery step, and its deny row records `waited_ms` and no refusal;
/// (b) the second `set` of the same key is refused at once; its reply says
/// so and its row records the refusal. Both stay `backend_timeout` errors
/// with no result, and no reply or row carries the value.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_keychain_timeout_reply_and_audit_name_the_wait_then_the_refusal() {
    use crate::store::time_limit::TimeLimited;
    let fx = fixture();
    let (hung, release) = HungValues::new();
    let limited: Arc<dyn SecretBackend> = Arc::new(TimeLimited::new(
        Arc::clone(&hung) as Arc<dyn SecretBackend>,
        REFUSAL_HANG,
    ));
    let base = fx.backends();
    let factory: BackendFactory = Arc::new(move |id: &BackendId| match id.as_str() {
        "keychain" => Ok(Arc::clone(&limited)),
        _ => base(id),
    });
    let server = fx.start_with(factory).await;
    let params = json!({"project": fx.project(), "vault": "trusty/acme/web",
        "key": "HUNG_KEY", "value": FAKE_VALUE});

    let first = call(&fx.settings.socket, method::SET, params.clone()).await;
    let started = std::time::Instant::now();
    let second = call(&fx.settings.socket, method::SET, params).await;
    let second_took = started.elapsed();
    drop(release);

    let timeout_reply = |response: &RpcResponse| {
        assert!(response.result.is_none(), "{response:?}");
        let error = response.error.as_ref().expect("an error reply");
        let data = error.data.as_ref().expect("error data");
        assert_eq!(data["kind"], json!("keychain_access_prompt"), "{error:?}");
        assert_eq!(error.code, ErrorKind::KeychainAccessPrompt.code());
        assert!(!wire(response).contains(FAKE_VALUE), "{error:?}");
        assert!(
            error.message.contains("pkill -x trusty-secrets"),
            "{error:?}"
        );
        (error.message.clone(), data.clone())
    };
    let (message, data) = timeout_reply(&first);
    assert!(
        message.starts_with(
            "secrets.set: the Keychain did not answer in time: this call waited 2.0 s"
        ),
        "{message}"
    );
    assert_eq!(data["abandoned_item"], json!(false));
    assert_eq!(data["waited_ms"], json!(2000));
    let (message, data) = timeout_reply(&second);
    assert!(
        message.starts_with("secrets.set: refused at once:"),
        "{message}"
    );
    assert_eq!(data["abandoned_item"], json!(true));
    assert_eq!(data["waited_ms"], json!(0));
    assert!(
        second_took < REFUSAL_BOUND,
        "the refusal waited {second_took:?}, bound {REFUSAL_BOUND:?}, hang {REFUSAL_HANG:?}"
    );

    let waits: Vec<BackendWait> = records(&fx)
        .into_iter()
        .filter(|r| r.reason.as_ref().map(AuditReason::as_str) == Some("keychain_access_prompt"))
        .map(|r| r.backend_wait.expect("a timeout row records its wait"))
        .collect();
    assert_eq!(waits.len(), 2, "{waits:?}");
    assert_eq!(
        (waits[0].backend.as_str(), waits[0].waited_ms),
        ("keychain", 2000)
    );
    assert!(!waits[0].abandoned_item);
    assert_eq!((waits[1].waited_ms, waits[1].abandoned_item), (0, true));
    let log = std::fs::read_to_string(audit_log(&fx)).unwrap();
    assert!(!log.contains(FAKE_VALUE));
    server.stop().await;
}

/// Why: #11215 — each time-out case needs its own sentence and the way out.
/// What: a wait, an at-once refusal, a call with no time left, and another
/// backend each get their text; a kind other than `backend_timeout` keeps
/// its fixed text even with a note.
/// Test: itself.
#[test]
fn timeout_reply_text_names_wait_or_refusal_and_the_recovery() {
    use crate::store::timeout_note::TimeoutNote;
    let note = |backend: &str, ms, abandoned_item| TimeoutNote {
        backend: backend.to_owned(),
        waited: Duration::from_millis(ms),
        abandoned_item,
        service: None,
        in_blob: false,
        stop: None,
    };
    let text = |n: &TimeoutNote| errors::timeout_text(n);
    assert!(
        text(&note("keychain", 15_000, false))
            .starts_with("the Keychain did not answer in time: this call waited 15.0 s")
    );
    assert!(text(&note("keychain", 0, true)).starts_with("refused at once: an earlier call"));
    assert!(text(&note("keychain", 0, false)).starts_with("the Keychain was not called"));
    assert!(text(&note("file", 2_000, false)).starts_with("the file backend did not answer"));
    for n in [note("keychain", 1, false), note("keychain", 0, true)] {
        assert!(text(&n).contains("pkill -x trusty-secrets"), "{}", text(&n));
    }
    // #11786: the item and the vault blob that may hold it are named.
    let named = text(&TimeoutNote {
        service: Some("trusty-secrets.agents-deny-migrated".to_owned()),
        in_blob: true,
        ..note("keychain", 1_000, false)
    });
    assert!(
        named.contains(
            "`trusty-secrets.agents-deny-migrated` (or the vault blob `trusty-secrets.vault-blob`"
        ),
        "{named}"
    );
    let other =
        ErrorKind::BackendFailed.to_rpc_noted(method::SET, Some(&note("keychain", 1, false)));
    assert_eq!(
        other.message,
        format!("{}: {}", method::SET, ErrorKind::BackendFailed.text())
    );
    let bare = ErrorKind::BackendTimeout.to_rpc_noted(method::SET, None);
    assert_eq!(
        bare.message,
        format!("{}: {}", method::SET, ErrorKind::BackendTimeout.text())
    );
}

/// Why: #11429 — a `set` blocked on a Keychain access prompt came back as a
/// generic `backend_timeout`, and a client that gave up first reported "Not
/// stored" although the write could still land once the prompt was approved.
/// What: behind the real [`TimeLimited`] wrapper, a `set` that hangs on the
/// Keychain answers the distinct kind `keychain_access_prompt` (code -32089)
/// within its limit, says the outcome is unknown and points at
/// `tm secrets list`, never claims the value was not stored, and carries no
/// value. A time-out of a non-Keychain backend stays `backend_timeout`.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn keychain_prompt_timeout_on_set_answers_its_own_kind_with_outcome_unknown() {
    use crate::store::time_limit::TimeLimited;
    let fx = fixture();
    let (hung, release) = HungValues::new();
    let limited: Arc<dyn SecretBackend> = Arc::new(TimeLimited::new(
        Arc::clone(&hung) as Arc<dyn SecretBackend>,
        HUNG_LIMIT,
    ));
    let base = fx.backends();
    let factory: BackendFactory = Arc::new(move |id: &BackendId| match id.as_str() {
        "keychain" => Ok(Arc::clone(&limited)),
        _ => base(id),
    });
    let server = fx.start_with(factory).await;
    let params = json!({"project": fx.project(), "vault": "trusty/acme/web",
        "key": "PROMPT_KEY", "value": FAKE_VALUE});
    let started = std::time::Instant::now();
    let reply = call(&fx.settings.socket, method::SET, params).await;
    let took = started.elapsed();
    drop(release);

    assert!(reply.result.is_none(), "{reply:?}");
    let error = reply.error.as_ref().expect("an error reply");
    let data = error.data.as_ref().expect("error data");
    assert_eq!(data["kind"], json!("keychain_access_prompt"), "{error:?}");
    assert_eq!(error.code, -32089, "{error:?}");
    assert!(error.message.contains("outcome unknown"), "{error:?}");
    assert!(error.message.contains("tm secrets list"), "{error:?}");
    assert!(
        !error.message.to_lowercase().contains("not stored"),
        "{error:?}"
    );
    assert!(!wire(&reply).contains(FAKE_VALUE), "{error:?}");
    assert!(took < HUNG_LIMIT * 10, "the reply waited {took:?}");
    server.stop().await;

    // The error arm: only a Keychain time-out is a prompt.
    let timeout = |backend: &str| crate::api::SecretsError::Timeout {
        backend: backend.to_owned(),
        operation: "set",
        vault: "v".to_owned(),
        key: "k".to_owned(),
        waited: Duration::from_secs(1),
    };
    assert_eq!(
        ErrorKind::from(timeout("keychain")).as_str(),
        "keychain_access_prompt"
    );
    assert_eq!(ErrorKind::from(timeout("file")).as_str(), "backend_timeout");
}

/// Why: #11429 — a `set` cut at the Keychain time limit is abandoned, not
/// stopped. Once its prompt was approved the value landed, but the index row
/// was never written, so `tm secrets list`, the check the
/// `keychain_access_prompt` reply names, still showed the key missing and
/// the approved write looked failed.
/// What: behind the real [`TimeLimited`] wrapper, a `set` of a new key that
/// hangs answers `keychain_access_prompt`, and `list` does not show the key;
/// once the hang ends (the prompt is approved) and the write lands, `list`
/// shows the key with its length within a bounded wait, and no value.
/// Red before the fix: `list` never showed the key.
/// Test: itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn set_approved_after_its_keychain_timeout_is_listed() {
    use crate::store::time_limit::TimeLimited;
    let fx = fixture();
    let (hung, release) = HungValues::new();
    let limited: Arc<dyn SecretBackend> = Arc::new(TimeLimited::new(
        Arc::clone(&hung) as Arc<dyn SecretBackend>,
        HUNG_LIMIT,
    ));
    let base = fx.backends();
    let factory: BackendFactory = Arc::new(move |id: &BackendId| match id.as_str() {
        "keychain" => Ok(Arc::clone(&limited)),
        _ => base(id),
    });
    let server = fx.start_with(factory).await;
    let socket = &fx.settings.socket;
    let vault = "trusty/acme/web";
    let listed = || json!({"project": fx.project(), "vault": vault});
    let params = json!({"project": fx.project(), "vault": vault,
        "key": "PROMPT_KEY", "value": FAKE_VALUE});
    let reply = call(socket, method::SET, params).await;
    let kind = reply.error.as_ref().and_then(|e| e.data.as_ref());
    assert_eq!(
        kind.map(|d| &d["kind"]),
        Some(&json!("keychain_access_prompt")),
        "{reply:?}"
    );
    let before = ok(call(socket, method::LIST, listed()).await);
    assert_eq!(before["keys"], json!([]), "listed before it landed");

    // The prompt is approved: the abandoned write lands.
    drop(release);
    let until = std::time::Instant::now() + Duration::from_secs(5);
    let after = loop {
        let list = ok(call(socket, method::LIST, listed()).await);
        if list["keys"] != json!([]) || std::time::Instant::now() >= until {
            break list;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    server.stop().await;

    assert_eq!(after["keys"][0]["name"], json!("PROMPT_KEY"), "{after}");
    assert_eq!(
        after["keys"][0]["length"],
        json!(FAKE_VALUE.chars().count()),
        "{after}"
    );
    assert!(!after.to_string().contains(FAKE_VALUE), "{after}");
    let stored = hung
        .inner
        .get(
            &VaultName::new(vault).unwrap(),
            &SecretKey::new("PROMPT_KEY").unwrap(),
        )
        .unwrap()
        .expect("the approved write landed");
    assert_eq!(stored.expose(), FAKE_VALUE);
}

/// Run `Gate::late_row_audit`'s record for a `secrets.set` of
/// `LATE_KEY` that answered `keychain_access_prompt`, with a lock time-out.
fn record_a_late_row_failure(state: &State) {
    use crate::server::gate::{Recording, audited};
    use crate::server::methods::Caller;
    let (vault, key) = (
        vault("trusty/acme/web"),
        SecretKey::new("LATE_KEY").unwrap(),
    );
    let replied = audited(
        state,
        Caller::new(Some(4242)),
        AuditMethod::Set,
        Recording::Once,
        |gate| {
            gate.name(&vault, Some(&key));
            let late = gate.late_row_audit();
            late(
                &vault,
                &key,
                SecretsError::LockTimeout {
                    path: PathBuf::from("/tmp/index/trusty-acme-web.json.lock"),
                    waited: Duration::from_secs(10),
                },
            );
            Err(ErrorKind::KeychainAccessPrompt)
        },
    );
    assert_eq!(replied, Err(ErrorKind::KeychainAccessPrompt));
}

/// The fixture's `index_busy` records.
fn late_row_records(fx: &Fixture) -> Vec<AuditRecord> {
    records(fx)
        .into_iter()
        .filter(|r| r.reason.as_ref().map(AuditReason::as_str) == Some("index_busy"))
        .collect()
}

/// Why: #11429 F1 — no test ran the closure `Gate::late_row_audit` returns:
/// its field mapping, a failed append, or a suppressed audit.
/// What: (a) the record is `secrets.set`, deny, `index_busy`, naming the
/// vault, the key and the caller pid, with no value or length field;
/// (b) with every `secrets.set` append failing, the closure returns without
/// a panic and no `index_busy` record lands (the stderr line is not
/// captured here); (c) with the machine config turning the audit off,
/// nothing is written at all.
/// Red when the closure maps a field wrongly, panics on a failed append, or
/// writes while suppressed.
/// Test: itself.
#[test]
fn late_row_audit_records_a_set_deny_and_never_panics_or_writes_when_off() {
    let fx = fixture();
    record_a_late_row_failure(&fx.state(fx.backends()));
    let late = late_row_records(&fx);
    assert_eq!(late.len(), 1, "{late:?}");
    let record = &late[0];
    assert_eq!(
        shape(record),
        (AuditMethod::Set, AuditDecision::Deny, Some("index_busy"))
    );
    assert_eq!(record.vault, Some(vault("trusty/acme/web")));
    assert_eq!(record.key, Some(SecretKey::new("LATE_KEY").unwrap()));
    assert_eq!(record.caller_pid, Some(4242));
    let text = std::fs::read_to_string(audit_log(&fx)).unwrap();
    let line = text.lines().find(|l| l.contains("index_busy")).unwrap();
    let fields: serde_json::Map<String, Value> = serde_json::from_str(line).unwrap();
    for absent in ["value", "length", "masked"] {
        assert!(!fields.contains_key(absent), "{absent:?} in {line}");
    }

    let failing = fixture();
    let state = failing.state(failing.backends());
    state.audit.fail_appends_of(AuditMethod::Set);
    record_a_late_row_failure(&state);
    assert!(late_row_records(&failing).is_empty());

    let off = fixture();
    std::fs::write(
        &off.settings.machine_config,
        "secrets:\n  default_backend: keychain\n  audit: false\n",
    )
    .unwrap();
    record_a_late_row_failure(&off.state(off.backends()));
    assert!(
        !audit_log(&off).exists(),
        "a suppressed audit wrote a record"
    );
}
