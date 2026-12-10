//! M25 account binding: refusal, isolation, sign-in state, and the view
//! (#12453).
//!
//! Why: every refusal branch here is fail-closed, so each test gives the probe
//! a "signed in" answer where it can: a branch that fell open would resolve,
//! and the test would fail. A probe call counter proves a refused path read no
//! store. All names and identities are synthetic.
//! Test: this module IS the test.

use super::*;
use crate::ask::bound_account::forced_account;
use crate::assistants::{AssistantHome, AssistantInstanceId};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A probe with one fixed answer that counts every lookup.
struct FakeProbe {
    answer: Result<bool, &'static str>,
    calls: AtomicUsize,
}

impl FakeProbe {
    fn new(answer: Result<bool, &'static str>) -> Self {
        Self {
            answer,
            calls: AtomicUsize::new(0),
        }
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl SignInProbe for FakeProbe {
    fn signed_in(&self, _check: &SignInCheck<'_>) -> Result<bool, &'static str> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.answer
    }
}

fn slack(identity: &str) -> AccountEntry {
    AccountEntry {
        provider: "slack".into(),
        identity: identity.into(),
        credential_ref: Some(format!("slack/{identity}")),
    }
}

fn gworkspace(identity: &str) -> AccountEntry {
    AccountEntry {
        provider: "gworkspace".into(),
        identity: identity.into(),
        credential_ref: None,
    }
}

const BINDING: &str = r#"{"id":"team","name":"Team","provider":"slack","target":"C123456","enabled":true,"send_enabled":true}"#;

/// Two assistants, each with its own manifest and channels file.
fn roster(alpha: &str, beta: &str) -> (tempfile::TempDir, Vec<PathBuf>) {
    let dir = tempfile::tempdir().expect("tempdir");
    for (name, channels) in [("alpha", alpha), ("beta", beta)] {
        std::fs::write(
            dir.path().join(format!("{name}.toml")),
            format!("[agent]\nname='{name}'\n"),
        )
        .expect("manifest");
        std::fs::write(dir.path().join(format!("{name}.channels.json")), channels)
            .expect("channels");
    }
    let dirs = vec![dir.path().to_path_buf()];
    (dir, dirs)
}

fn tabled(accounts: &[AccountEntry]) -> String {
    format!(
        r#"{{"bindings":[{BINDING}],"accounts":{}}}"#,
        serde_json::to_string(accounts).expect("accounts")
    )
}

/// A: alpha asks for an identity only beta binds; refused, and no store read.
#[tokio::test]
async fn an_identity_bound_only_to_another_assistant_is_refused_unprobed() {
    let (_dir, dirs) = roster(
        &tabled(&[slack("alpha-team")]),
        &tabled(&[slack("beta-team"), gworkspace("beta-mail")]),
    );
    let probe = FakeProbe::new(Ok(true));
    for (provider, identity) in [("slack", "beta-team"), ("gworkspace", "beta-mail")] {
        let refused = resolve_for_event(&dirs, "alpha", provider, identity, &probe).await;
        assert_eq!(
            refused,
            Err(AccountError::NotBound {
                provider: provider.into(),
                identity: identity.into(),
            })
        );
    }
    assert_eq!(
        probe.calls(),
        0,
        "a refused account must not reach any store"
    );
}

/// B: each assistant resolves its own account and nothing else.
#[tokio::test]
async fn two_assistants_each_resolve_only_their_own_account() {
    let (_dir, dirs) = roster(
        &tabled(&[slack("alpha-team")]),
        &tabled(&[slack("beta-team")]),
    );
    let probe = FakeProbe::new(Ok(true));
    let alpha = resolve_for_event(&dirs, "alpha", "slack", "alpha-team", &probe).await;
    assert_eq!(alpha, Ok(slack("alpha-team")));
    let beta = resolve_for_event(&dirs, "beta", "slack", "beta-team", &probe).await;
    assert_eq!(beta, Ok(slack("beta-team")));
    for (asker, other) in [("alpha", "beta-team"), ("beta", "alpha-team")] {
        assert!(matches!(
            resolve_for_event(&dirs, asker, "slack", other, &probe).await,
            Err(AccountError::NotBound { .. })
        ));
    }
    assert_eq!(probe.calls(), 2, "only the two own-account lookups probed");
}

/// C: bound but not signed in names provider and identity, and nothing else.
#[test]
fn a_bound_account_not_signed_in_needs_sign_in() {
    let probe = FakeProbe::new(Ok(false));
    for entry in [slack("alpha-team"), gworkspace("alpha-mail")] {
        let outcome = resolve_in(
            Some(std::slice::from_ref(&entry)),
            &entry.provider,
            &entry.identity,
            &probe,
        );
        let error = match outcome {
            Err(error @ AccountError::SignInNeeded { .. }) => error,
            other => panic!("expected sign-in needed, got {other:?}"),
        };
        let text = error.to_string();
        assert!(text.starts_with("sign-in needed"), "{text}");
        assert!(
            text.contains(&entry.provider) && text.contains(&entry.identity),
            "{text}"
        );
    }
}

/// E and D: no table binds nothing; it never falls back to any identity.
#[tokio::test]
async fn a_file_with_no_accounts_table_binds_nothing() {
    let legacy = format!("[{BINDING}]");
    let (dir, dirs) = roster(&legacy, r#"{"bindings":[]}"#);
    let probe = FakeProbe::new(Ok(true));
    for asker in ["alpha", "beta"] {
        assert_eq!(
            resolve_for_event(&dirs, asker, "slack", "alpha-team", &probe).await,
            Err(AccountError::NoAccountsTable)
        );
    }
    std::fs::remove_file(dir.path().join("beta.channels.json")).expect("remove");
    assert_eq!(
        resolve_for_event(&dirs, "beta", "slack", "alpha-team", &probe).await,
        Err(AccountError::NoAccountsTable),
        "a missing file is no table"
    );
    assert_eq!(probe.calls(), 0);
    // Today's channel load of the legacy file is unchanged.
    let (_, raw, bindings) = crate::operations::agent_channels::load_at_with(&dirs, "alpha", &[])
        .await
        .expect("legacy file loads");
    assert_eq!(raw, legacy);
    assert_eq!(bindings.len(), 1);
}

/// D: an unreadable file, a malformed one and an unknown assistant refuse.
#[tokio::test]
async fn an_unreadable_or_malformed_file_refuses() {
    let unknown_key = r#"{"bindings":[],"accounts":[{"provider":"slack","identity":"alpha-team","credential_ref":"slack/alpha-team","default":true}]}"#;
    let (dir, dirs) = roster("{not json", unknown_key);
    let probe = FakeProbe::new(Ok(true));
    assert_eq!(
        resolve_for_event(&dirs, "alpha", "slack", "alpha-team", &probe).await,
        Err(AccountError::Malformed)
    );
    assert_eq!(
        resolve_for_event(&dirs, "beta", "slack", "alpha-team", &probe).await,
        Err(AccountError::Malformed)
    );
    let path = dir.path().join("alpha.channels.json");
    std::fs::remove_file(&path).expect("remove");
    std::fs::create_dir(&path).expect("a directory where the file belongs");
    assert_eq!(
        resolve_for_event(&dirs, "alpha", "slack", "alpha-team", &probe).await,
        Err(AccountError::Unreadable)
    );
    for asker in ["gamma", "../alpha"] {
        assert!(matches!(
            resolve_for_event(&dirs, asker, "slack", "alpha-team", &probe).await,
            Err(AccountError::UnknownAssistant(_))
        ));
    }
    assert_eq!(probe.calls(), 0);
}

/// D: a path-shaped name cannot reach a channels file outside the dirs.
///
/// Why: `inner/../other/beta.toml` is a real manifest, so only the name guard
/// stops `../other/beta` from resolving the signed-in account beside it.
#[tokio::test]
async fn a_path_shaped_assistant_name_cannot_read_another_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let inner = dir.path().join("inner");
    let other = dir.path().join("other");
    for sub in [&inner, &other] {
        std::fs::create_dir(sub).expect("dir");
    }
    std::fs::write(other.join("beta.toml"), "[agent]\nname='beta'\n").expect("manifest");
    std::fs::write(
        other.join("beta.channels.json"),
        tabled(&[slack("beta-team")]),
    )
    .expect("channels");
    let dirs = vec![inner];
    let probe = FakeProbe::new(Ok(true));
    assert_eq!(
        resolve_for_event(&dirs, "../other/beta", "slack", "beta-team", &probe).await,
        Err(AccountError::UnknownAssistant("../other/beta".into()))
    );
    assert_eq!(
        probe.calls(),
        0,
        "the other file's account was never probed"
    );
}

/// D: every misconfigured row refuses before any store is read.
#[test]
fn a_misconfigured_entry_refuses_before_any_lookup() {
    let probe = FakeProbe::new(Ok(true));
    let rows = [
        AccountEntry {
            provider: "notion".into(),
            ..slack("alpha-team")
        },
        AccountEntry {
            credential_ref: None,
            ..slack("alpha-team")
        },
        AccountEntry {
            credential_ref: Some("github/alpha-team".into()),
            ..slack("alpha-team")
        },
        AccountEntry {
            credential_ref: Some("gworkspace/alpha-mail".into()),
            ..gworkspace("alpha-mail")
        },
        AccountEntry {
            identity: " ".into(),
            ..gworkspace("alpha-mail")
        },
    ];
    for entry in rows {
        let outcome = resolve_in(
            Some(std::slice::from_ref(&entry)),
            &entry.provider,
            &entry.identity,
            &probe,
        );
        assert!(
            matches!(outcome, Err(AccountError::InvalidEntry { .. })),
            "{entry:?} -> {outcome:?}"
        );
    }
    assert_eq!(probe.calls(), 0);
}

/// D: a row cannot relabel another identity's credential as its own.
#[test]
fn a_credential_ref_naming_another_identity_is_refused() {
    let probe = FakeProbe::new(Ok(true));
    let entry = AccountEntry {
        credential_ref: Some("slack/beta-team".into()),
        ..slack("alpha-team")
    };
    let outcome = resolve_in(
        Some(std::slice::from_ref(&entry)),
        "slack",
        "alpha-team",
        &probe,
    );
    assert!(
        matches!(outcome, Err(AccountError::InvalidEntry { .. })),
        "{outcome:?}"
    );
    assert_eq!(probe.calls(), 0);
}

/// D: a failed lookup is unavailable with its cause, never signed in.
#[test]
fn a_failed_lookup_is_unavailable_never_signed_in() {
    let probe = FakeProbe::new(Err("the account store could not be read"));
    let outcome = resolve_in(
        Some(&[gworkspace("alpha-mail")][..]),
        "gworkspace",
        "alpha-mail",
        &probe,
    );
    assert_eq!(
        outcome,
        Err(AccountError::Unavailable {
            provider: "gworkspace".into(),
            identity: "alpha-mail".into(),
            cause: "the account store could not be read",
        })
    );
}

/// D: a doubly bound identity refuses rather than taking the first row.
#[test]
fn a_doubly_bound_identity_is_ambiguous() {
    let probe = FakeProbe::new(Ok(true));
    let rows = [slack("alpha-team"), slack("alpha-team")];
    assert!(matches!(
        resolve_in(Some(&rows[..]), "slack", "alpha-team", &probe),
        Err(AccountError::Ambiguous { .. })
    ));
    assert_eq!(probe.calls(), 0);
}

/// Answers by identity: `*-in` signed in, `*-out` not, anything else fails.
struct ByIdentity;

impl SignInProbe for ByIdentity {
    fn signed_in(&self, check: &SignInCheck<'_>) -> Result<bool, &'static str> {
        let identity = match check {
            SignInCheck::AccountStore { identity } => *identity,
            SignInCheck::Credential { reference, .. } => {
                reference.split_once('/').map_or("", |(_, q)| q)
            }
        };
        match identity {
            i if i.ends_with("-in") => Ok(true),
            i if i.ends_with("-out") => Ok(false),
            _ => Err("the credential store could not answer for this account"),
        }
    }
}

/// F: each state shows; no credential reference appears in view or error text.
#[test]
fn the_view_reports_each_state_and_never_a_credential() {
    let rows = [
        slack("alpha-in"),
        gworkspace("alpha-out"),
        slack("alpha-down"),
        AccountEntry {
            credential_ref: Some("slack/zz-foreign-target".into()),
            ..slack("alpha-bad")
        },
    ];
    let view = accounts_view(Some(&rows[..]), &ByIdentity);
    let states: Vec<(&str, &str)> = view
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            (
                row["identity"].as_str().unwrap_or_default(),
                row["state"].as_str().unwrap_or_default(),
            )
        })
        .collect();
    assert_eq!(
        states,
        vec![
            ("alpha-in", "signed_in"),
            ("alpha-out", "sign_in_needed"),
            ("alpha-down", "unavailable"),
            ("alpha-bad", "unavailable"),
        ]
    );
    assert!(view[0]["cause"].is_null());
    assert_eq!(view[1]["provider"], "gworkspace");
    assert!(
        view[2]["cause"]
            .as_str()
            .is_some_and(|cause| cause.contains("could not answer")),
        "{view}"
    );
    let rendered = view.to_string();
    assert!(
        states.len() == rows.len()
            && view
                .as_array()
                .is_some_and(|all| all.iter().all(|row| row.get("credential_ref").is_none())),
        "{rendered}"
    );
    for row in &rows {
        let reference = row.credential_ref.as_deref().unwrap_or("zz-never");
        assert!(!rendered.contains(reference), "{rendered}");
        if let Err(error) = resolve_in(
            Some(std::slice::from_ref(row)),
            &row.provider,
            &row.identity,
            &ByIdentity,
        ) {
            assert!(!error.to_string().contains(reference), "{error}");
            assert!(!format!("{error:?}").contains(reference), "{error:?}");
        }
    }
    assert_eq!(accounts_view(None, &ByIdentity), json!([]));
}

/// F: a doubly bound identity shows unavailable on both rows, unprobed.
#[test]
fn the_view_reports_a_doubly_bound_identity_unavailable() {
    let probe = FakeProbe::new(Ok(true));
    let rows = [
        slack("alpha-team"),
        slack("alpha-team"),
        slack("alpha-solo"),
    ];
    let view = accounts_view(Some(&rows[..]), &probe);
    for row in &view.as_array().expect("rows")[..2] {
        assert_eq!(row["state"], "unavailable", "{view}");
        assert!(
            row["cause"]
                .as_str()
                .is_some_and(|cause| cause.contains("bound more than once")),
            "{view}"
        );
    }
    assert_eq!(view[2]["state"], "signed_in", "{view}");
    assert_eq!(probe.calls(), 1, "only the singly bound row is probed");
}

/// E: a legacy array parses with no table and renders back byte-for-byte.
#[test]
fn a_legacy_array_file_loads_with_no_accounts_table() {
    let raw = format!("[{BINDING}]");
    let file = parse_file(&raw).expect("legacy array");
    assert!(file.accounts.is_none());
    assert_eq!(file.bindings.len(), 1);
    let stored: Vec<Binding> = serde_json::from_str(&raw).expect("legacy parse");
    assert_eq!(
        render_file(&file.bindings, None).expect("render"),
        serde_json::to_vec_pretty(&stored).expect("legacy render")
    );
    for bad in ["null", "3", r#"{"bindings":[],"extra":1}"#] {
        assert!(
            parse_file(bad).is_err(),
            "{bad} must not read as an empty file"
        );
    }
}

/// E: a duplicated key is a parse error in either shape (#12453).
///
/// Why: a last-wins parse would load the file and the next save would drop the
/// shadowed value. Each clean twin parses, so only the duplicate is at fault.
#[test]
fn a_duplicated_key_is_a_parse_error() {
    let account = r#"{"provider":"slack","identity":"alpha-team"}"#;
    let row = r#""name":"Mail","provider":"gworkspace","target":"label:INBOX""#;
    let cases = [
        (
            format!(r#"{{"accounts":[{account}],"bindings":[],"accounts":[]}}"#),
            format!(r#"{{"accounts":[{account}],"bindings":[]}}"#),
        ),
        (
            format!(r#"[{{"id":"mail","id":"other",{row}}}]"#),
            format!(r#"[{{"id":"mail",{row}}}]"#),
        ),
        (
            r#"{"accounts":[{"provider":"slack","identity":"alpha-team","identity":"beta-team"}]}"#
                .to_string(),
            format!(r#"{{"accounts":[{account}]}}"#),
        ),
    ];
    for (duplicated, clean) in &cases {
        assert!(parse_file(clean).is_ok(), "{clean} must load");
        assert!(
            parse_file(duplicated).is_err(),
            "{duplicated} must not load"
        );
    }
}

/// E: a tabled file keeps its accounts through a render.
#[test]
fn a_tabled_file_round_trips_its_accounts() {
    let accounts = [slack("alpha-team"), gworkspace("alpha-mail")];
    let file = parse_file(&tabled(&accounts)).expect("tabled");
    assert_eq!(file.accounts.as_deref(), Some(&accounts[..]));
    let bytes = render_file(&file.bindings, file.accounts.as_deref()).expect("render");
    let again = parse_file(std::str::from_utf8(&bytes).expect("utf8")).expect("reparse");
    assert_eq!(again.accounts.as_deref(), Some(&accounts[..]));
    assert_eq!(again.bindings.len(), 1);
}

/// The host probe's credential lookup tells absent from present.
#[test]
#[serial_test::serial]
fn credential_presence_tells_missing_from_present() {
    let _home_guard = crate::test_env::lock_home();
    let mut sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    sandbox.set("SLACK_APP_TOKEN", "xapp-12453-not-a-real-token");
    let slack = crate::channels::slack::SLACK_CREDENTIALS;
    assert_eq!(
        crate::channels::credentials::credential_present("slack-app", slack, "SLACK_").ok(),
        Some(true)
    );
    assert_eq!(
        crate::channels::credentials::credential_present("slack-user", slack, "SLACK_").ok(),
        Some(false)
    );
    assert!(crate::channels::credentials::credential_present("github", slack, "SLACK_").is_err());
}

/// D: the real host probe answers a failed store with `Err`, never signed in.
///
/// Why: every other test uses a fake probe. This one drives `HostProbe` over a
/// sandboxed `$HOME`, so a failure arm that fell open would fail an assert.
#[test]
#[serial_test::serial]
fn the_host_probe_never_reads_a_failed_store_as_signed_in() {
    let _home_guard = crate::test_env::lock_home();
    let mut sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    sandbox.set("SLACK_APP_TOKEN", "xapp-12453-not-a-real-token");
    let credential = |reference: &'static str| SignInCheck::Credential {
        reference,
        allowed: crate::channels::slack::SLACK_CREDENTIALS,
        env_prefix: "SLACK_",
    };
    assert_eq!(HostProbe.signed_in(&credential("slack-app")), Ok(true));
    assert_eq!(HostProbe.signed_in(&credential("slack-user")), Ok(false));
    assert_eq!(
        HostProbe.signed_in(&credential("github")),
        Err("the credential store could not answer for this account")
    );
    let mailbox = SignInCheck::AccountStore {
        identity: "fixture-mail",
    };
    assert_eq!(HostProbe.signed_in(&mailbox), Ok(false), "no store file");
    let store_dir = sandbox.home().join(".gworkspace-mcp");
    std::fs::create_dir_all(&store_dir).expect("store dir");
    let store = store_dir.join("tokens.json");
    std::fs::write(&store, "{}").expect("empty store");
    assert_eq!(HostProbe.signed_in(&mailbox), Ok(false), "no such profile");
    // #12453: `Ok(true)` only while the probe's copied path is the file
    // `TokenStorage::new` reads. The field set is `StoredToken`'s serde shape.
    let profile = r#"{"fixture-mail": {
        "version": 1,
        "metadata": {
            "service_name": "gworkspace-mcp",
            "provider": "google",
            "created_at": "2026-01-01T00:00:00Z",
            "last_refreshed": null,
            "email": "fixture-mail@example.com",
            "is_default": true
        },
        "token": {
            "access_token": "fixture-access-12453-not-a-real-token",
            "refresh_token": "fixture-refresh-12453-not-a-real-token",
            "expires_at": "2099-01-01T00:00:00Z",
            "scopes": [],
            "token_type": "Bearer"
        }
    }}"#;
    std::fs::write(&store, profile).expect("valid store");
    assert_eq!(HostProbe.signed_in(&mailbox), Ok(true), "a stored profile");
    std::fs::write(&store, "{not json").expect("corrupt store");
    assert_eq!(
        HostProbe.signed_in(&mailbox),
        Err("the account store could not be parsed")
    );
    std::fs::remove_file(&store).expect("remove");
    std::fs::create_dir(&store).expect("a directory where the store belongs");
    assert_eq!(
        HostProbe.signed_in(&mailbox),
        Err("the account store could not be read")
    );
}

// #12453: the gworkspace tool binding lives in the assistant's config.toml.

/// The home of assistant `name` under `root`, with `config` as config.toml.
fn home_with(root: &Path, name: &str, config: Option<&str>) -> AssistantHome {
    let home = AssistantHome::under(root, AssistantInstanceId::new(name).expect("id"));
    std::fs::create_dir_all(home.path()).expect("home dir");
    if let Some(config) = config {
        std::fs::write(home.config_path(), config).expect("config.toml");
    }
    home
}

fn bound_config(account: &str) -> String {
    format!("id = \"alpha\"\n\n[gworkspace]\naccount = \"{account}\"\n")
}

/// #12453: the `[gworkspace] account` profile, signed in, is the account,
/// and it comes through `forced_account`.
#[test]
fn a_config_account_resolves_through_forced_account() {
    let root = tempfile::tempdir().expect("tempdir");
    let home = home_with(root.path(), "alpha", Some(&bound_config(" alpha-mail ")));
    let probe = Arc::new(FakeProbe::new(Ok(true)));
    let binding = ConfigAccountBinding::with_probe(&home, probe.clone());
    assert_eq!(binding.assistant(), "alpha");
    assert_eq!(
        forced_account(&binding, "alpha", "gworkspace"),
        Ok("alpha-mail".to_string())
    );
    assert_eq!(probe.calls(), 1);
}

/// #12453, fail-closed: unset, blank, unreadable, malformed, not signed in
/// and an unreadable store each refuse with their cause; no fallback.
#[test]
fn an_unbound_or_signed_out_config_account_refuses() {
    let unbound = |assistant: &str| BindingError::NoBinding {
        assistant: assistant.into(),
        provider: "gworkspace".into(),
    };
    let cases: [(Option<&str>, Result<bool, &'static str>, &str); 7] = [
        (None, Ok(true), "no gworkspace account bound"),
        (
            Some("id = \"alpha\"\n"),
            Ok(true),
            "no gworkspace account bound",
        ),
        (
            Some("[gworkspace]\ncalendar = \"primary\"\n"),
            Ok(true),
            "no gworkspace account bound",
        ),
        (
            Some("[gworkspace]\naccount = \"  \"\n"),
            Ok(true),
            "empty account",
        ),
        (Some("[gworkspace\n"), Ok(true), "config.toml is malformed"),
        (
            Some("[gworkspace]\naccount = \"alpha-mail\"\n"),
            Ok(false),
            "sign-in needed",
        ),
        (
            Some("[gworkspace]\naccount = \"alpha-mail\"\n"),
            Err("the account store could not be read"),
            "the account store could not be read",
        ),
    ];
    for (config, answer, cause) in cases {
        let root = tempfile::tempdir().expect("tempdir");
        let home = home_with(root.path(), "alpha", config);
        let probe = Arc::new(FakeProbe::new(answer));
        let binding = ConfigAccountBinding::with_probe(&home, probe.clone());
        let refused = forced_account(&binding, "alpha", "gworkspace").expect_err("refused");
        assert!(refused.to_string().contains(cause), "{config:?}: {refused}");
        if cause.starts_with("no gworkspace") {
            assert_eq!(refused, unbound("alpha"));
            assert_eq!(probe.calls(), 0, "an unbound home reads no store");
        }
    }
    let root = tempfile::tempdir().expect("tempdir");
    let home = home_with(root.path(), "alpha", None);
    std::fs::create_dir(home.config_path()).expect("a directory where config.toml belongs");
    let binding = ConfigAccountBinding::with_probe(&home, Arc::new(FakeProbe::new(Ok(true))));
    let refused = forced_account(&binding, "alpha", "gworkspace").expect_err("refused");
    assert!(
        refused.to_string().contains("could not be read"),
        "{refused}"
    );
}

/// #12453, fail-closed: a home answers only for its own assistant and only
/// for gworkspace, before any store is read.
#[test]
fn another_assistant_or_provider_is_refused() {
    let root = tempfile::tempdir().expect("tempdir");
    let home = home_with(root.path(), "alpha", Some(&bound_config("alpha-mail")));
    let probe = Arc::new(FakeProbe::new(Ok(true)));
    let binding = ConfigAccountBinding::with_probe(&home, probe.clone());
    assert_eq!(
        binding.resolve("beta", "gworkspace"),
        Err(BindingError::NoBinding {
            assistant: "beta".into(),
            provider: "gworkspace".into()
        })
    );
    assert_eq!(
        forced_account(&binding, "alpha", "slack"),
        Err(BindingError::NoBinding {
            assistant: "alpha".into(),
            provider: "slack".into()
        })
    );
    assert_eq!(probe.calls(), 0);
}

/// #12453: a gworkspace row in the channels accounts table binds no tool
/// account; only `config.toml` does.
#[test]
fn the_channels_accounts_table_is_ignored_for_tool_binding() {
    let root = tempfile::tempdir().expect("tempdir");
    let home = home_with(root.path(), "alpha", Some("id = \"alpha\"\n"));
    let row = r#"{"bindings":[],"accounts":[{"provider":"gworkspace","identity":"alpha-mail"}]}"#;
    std::fs::create_dir_all(home.agents_dir()).expect("agents dir");
    for dir in [home.path().to_path_buf(), home.agents_dir()] {
        std::fs::write(dir.join("alpha.toml"), "[agent]\nname='alpha'\n").expect("manifest");
        std::fs::write(dir.join("alpha.channels.json"), row).expect("channels");
    }
    let probe = Arc::new(FakeProbe::new(Ok(true)));
    let binding = ConfigAccountBinding::with_probe(&home, probe.clone());
    assert_eq!(
        forced_account(&binding, "alpha", "gworkspace"),
        Err(BindingError::NoBinding {
            assistant: "alpha".into(),
            provider: "gworkspace".into()
        })
    );
    assert_eq!(probe.calls(), 0);
}

/// #12453: two assistants may name one profile; both resolve to it.
#[test]
fn two_assistants_may_name_one_profile() {
    let root = tempfile::tempdir().expect("tempdir");
    for name in ["alpha", "beta"] {
        let config = "[gworkspace]\naccount = \"shared-mail\"\n";
        let home = home_with(root.path(), name, Some(config));
        let binding = ConfigAccountBinding::with_probe(&home, Arc::new(FakeProbe::new(Ok(true))));
        assert_eq!(
            forced_account(&binding, name, "gworkspace"),
            Ok("shared-mail".to_string()),
            "{name}"
        );
    }
}

/// #12453: absent ids take their defaults; set ids are returned as written.
#[test]
fn gworkspace_settings_default_and_validate() {
    let defaults = GworkspaceConfig::default().settings().expect("defaults");
    assert_eq!(defaults.calendar, DEFAULT_OWN_CALENDAR);
    assert_eq!(defaults.owner_calendar, None);
    assert_eq!(defaults.task_list, DEFAULT_TASK_LIST);
    let set = GworkspaceConfig {
        account: Some("alpha-mail".into()),
        accounts: None,
        calendar: Some("assistant-cal@example.com".into()),
        owner_calendar: Some("owner-cal@example.com".into()),
        task_list: Some("AssistantList01".into()),
    };
    assert_eq!(
        set.settings(),
        Ok(GworkspaceSettings {
            calendar: "assistant-cal@example.com".into(),
            owner_calendar: Some("owner-cal@example.com".into()),
            task_list: "AssistantList01".into(),
        })
    );
}

/// #12453 item 4, fail-closed: blank, badly shaped or equal ids refuse with
/// a cause, and the binding surfaces that cause before any backend call.
#[test]
fn bad_gworkspace_settings_refuse_with_a_cause() {
    let long = "a".repeat(1025);
    let table =
        |calendar: Option<&str>, owner: Option<&str>, list: Option<&str>| GworkspaceConfig {
            account: Some("alpha-mail".into()),
            accounts: None,
            calendar: calendar.map(Into::into),
            owner_calendar: owner.map(Into::into),
            task_list: list.map(Into::into),
        };
    let cases = [
        (table(Some(" "), None, None), "the calendar id is empty"),
        (
            table(Some("cal#x@example.com"), None, None),
            "not a calendar id",
        ),
        (table(Some("cal?x"), None, None), "not a calendar id"),
        (table(Some("a/b"), None, None), "not a calendar id"),
        (table(Some(long.as_str()), None, None), "not a calendar id"),
        (table(None, Some(""), None), "owner calendar id is empty"),
        (
            table(None, Some("o wner"), None),
            "owner calendar id is not",
        ),
        (table(None, Some("PRIMARY"), None), "must differ"),
        (
            table(Some("Cal@example.com"), Some("cal@EXAMPLE.com"), None),
            "must differ",
        ),
        (table(None, None, Some("")), "task list id is empty"),
        (
            table(None, None, Some("../users/@me/lists")),
            "not a task list id",
        ),
    ];
    for (config, cause) in cases {
        let refused = config.settings().expect_err("refused");
        assert!(refused.contains(cause), "{config:?}: {refused}");
    }
    let root = tempfile::tempdir().expect("tempdir");
    let config = format!("{}calendar = \"a/b\"\n", bound_config("alpha-mail"));
    let home = home_with(root.path(), "alpha", Some(&config));
    let binding = ConfigAccountBinding::with_probe(&home, Arc::new(FakeProbe::new(Ok(true))));
    let refused = binding.settings().expect_err("refused");
    assert!(
        refused.to_string().contains("not a calendar id"),
        "{refused}"
    );
}

// #12453: `[gworkspace] accounts` — several accounts for one assistant.

/// A probe where only the listed identities are signed in.
struct SignedIn(&'static [&'static str]);

impl SignInProbe for SignedIn {
    fn signed_in(&self, check: &SignInCheck<'_>) -> Result<bool, &'static str> {
        match check {
            SignInCheck::AccountStore { identity } => Ok(self.0.contains(identity)),
            SignInCheck::Credential { .. } => Ok(false),
        }
    }
}

/// The set of a home whose `[gworkspace]` table is `table`.
fn set_of(table: &str, signed_in: &'static [&'static str]) -> Result<AccountSet, BindingError> {
    let root = tempfile::tempdir().expect("tempdir");
    let config = format!("id = \"alpha\"\n\n[gworkspace]\n{table}\n");
    let home = home_with(root.path(), "alpha", Some(&config));
    let binding = ConfigAccountBinding::with_probe(&home, Arc::new(SignedIn(signed_in)));
    binding.resolve_set("alpha", "gworkspace")
}

/// The set is `accounts` plus `account`, primary first and without
/// duplicates; a legacy single `account` is the primary alone, and `account`
/// still resolves to the primary.
#[test]
fn a_gworkspace_accounts_set_resolves_with_the_primary_first() {
    let both = "account = \"acct-a\"\naccounts = [\" acct-b \", \"acct-a\", \"acct-c\"]";
    let set = set_of(both, &["acct-a", "acct-b", "acct-c"]).expect("set");
    assert_eq!(set.names(), ["acct-a", "acct-b", "acct-c"]);
    assert_eq!(set.primary(), "acct-a");
    let legacy = set_of("account = \"acct-a\"", &["acct-a"]).expect("legacy");
    assert_eq!(legacy, AccountSet::single("acct-a".into()));
}

/// Fail closed: an empty list, a blank entry, an entry that is not signed in,
/// `accounts` with no `account`, and a wrong-typed value each refuse the whole
/// set; the cause names the key and no entry is skipped.
#[test]
fn a_bad_gworkspace_accounts_set_refuses_naming_the_key() {
    let all: &[&str] = &["acct-a", "acct-b"];
    let cases = [
        (
            "account = \"acct-a\"\naccounts = []",
            all,
            "`gworkspace.accounts` is empty",
        ),
        (
            "account = \"acct-a\"\naccounts = [\"acct-b\", \" \"]",
            all,
            "holds an empty name",
        ),
        (
            "account = \"acct-a\"\naccounts = [\"acct-b\"]",
            &["acct-a"],
            "`gworkspace.accounts`: ",
        ),
        ("accounts = [\"acct-b\"]", all, "needs `gworkspace.account`"),
        (
            "account = \"acct-a\"\naccounts = \"acct-b\"",
            all,
            "config.toml is malformed",
        ),
        (
            "account = \"acct-a\"\naccounts = [\"acct-b\"]",
            &["acct-b"],
            "sign-in needed",
        ),
    ];
    for (table, signed_in, cause) in cases {
        let refused = set_of(table, signed_in).expect_err(table);
        assert!(refused.to_string().contains(cause), "{table}: {refused}");
    }
}
