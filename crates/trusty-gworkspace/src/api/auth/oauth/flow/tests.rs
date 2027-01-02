//! Unit tests for the `flow` consent orchestration module.
//!
//! Why: split out of `flow/mod.rs` to keep the production file under the
//! 500-SLOC cap (the pure helpers here carry a large, valuable test body).
//! What: exercises the offline-testable helpers — scope assembly, auth-URL
//! construction, client-creds parsing, default-mode decisions, and the
//! browser-vs-print-url consent prompt.
//! Test: this file IS the test module for `flow`.

use super::*;
use crate::api::constants::{
    GMAIL_SETTINGS_BASIC_SCOPE, OAUTH_SCOPES, READONLY_CALENDAR_SCOPES, READONLY_SCOPES,
};

#[test]
fn scope_string_matches_constant_set() {
    let s = assemble_scope_string();
    assert!(s.starts_with("openid "));
    assert!(s.contains("https://www.googleapis.com/auth/gmail.modify"));
    // #8539: Gmail filters/settings 403 without this scope in the consent request.
    assert!(s.contains("https://www.googleapis.com/auth/gmail.settings.basic"));
    assert!(s.contains("https://www.googleapis.com/auth/presentations"));
    assert_eq!(s.split(' ').count(), OAUTH_SCOPES.len());
}

#[test]
fn build_auth_url_contains_all_params() {
    let url = build_auth_url(
        "cid.apps.googleusercontent.com",
        "http://127.0.0.1:5000",
        "openid https://www.googleapis.com/auth/calendar",
        "CHALLENGE",
        "STATE",
    );
    assert!(url.starts_with(OAUTH_AUTH_URL));
    assert!(url.contains("client_id=cid.apps.googleusercontent.com"));
    assert!(url.contains("code_challenge=CHALLENGE"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state=STATE"));
    assert!(url.contains("access_type=offline"));
    assert!(url.contains("prompt=consent"));
    // redirect_uri and scope must be percent-encoded.
    assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A5000"));
    assert!(url.contains("scope=openid%20https"));
}

// #10746: ok-T20 read-only scope preset
/// Why: the preset must reach the consent URL, or Google grants the default.
/// What: the read-only scope string appears percent-encoded in the URL and
/// no write scope does.
/// Test: this test.
#[test]
fn readonly_preset_reaches_the_auth_url() {
    let scope = ScopePreset::ReadOnly.scope_string();
    let url = build_auth_url("cid", "http://127.0.0.1:5000", &scope, "C", "S");
    assert!(url.contains(&format!("scope={}", pkce::percent_encode(&scope))));
    assert!(url.contains("gmail.readonly"));
    assert!(!url.contains("gmail.modify"), "{url}");
    assert!(!url.contains("auth%2Fdrive%20"), "{url}");
}

/// Why: refresh and the read-only guard read the scopes recorded at consent.
/// What: when Google's token response omits `scope`, the stored token records
/// the requested preset; when it carries one, the granted set wins.
/// Test: this test.
#[test]
fn readonly_preset_reaches_the_stored_token() {
    let scope = ScopePreset::ReadOnly.scope_string();
    let mut resp = TokenResponse {
        access_token: "a".into(),
        refresh_token: Some("r".into()),
        expires_in: Some(3600),
        token_type: None,
        scope: None,
        id_token: None,
    };
    let stored = build_stored_token("ro", None, &resp, &scope);
    assert_eq!(stored.token.scopes, READONLY_SCOPES);
    resp.scope = Some("openid https://www.googleapis.com/auth/gmail.readonly".into());
    let stored = build_stored_token("ro", None, &resp, &scope);
    assert_eq!(
        stored.token.scopes,
        ["openid", "https://www.googleapis.com/auth/gmail.readonly"]
    );
}

#[test]
fn parses_flat_creds() {
    let c = parse_client_creds_json(r#"{"client_id":"a","client_secret":"b"}"#).unwrap();
    assert_eq!(c.client_id, "a");
    assert_eq!(c.client_secret, "b");
}

#[test]
fn parses_installed_creds() {
    let c = parse_client_creds_json(
            r#"{"installed":{"client_id":"x","client_secret":"y","redirect_uris":["http://localhost"]}}"#,
        )
        .unwrap();
    assert_eq!(c.client_id, "x");
    assert_eq!(c.client_secret, "y");
}

#[test]
fn default_profile_falls_back() {
    assert_eq!(effective_profile(None), DEFAULT_PROFILE);
    assert_eq!(effective_profile(Some("  ")), DEFAULT_PROFILE);
    assert_eq!(effective_profile(Some("work")), "work");
}

fn make_stored(name: &str, is_default: bool) -> StoredToken {
    StoredToken {
        version: 1,
        metadata: TokenMetadata {
            service_name: name.to_string(),
            provider: "google".into(),
            created_at: Utc::now(),
            last_refreshed: None,
            email: Some(format!("{name}@example.com")),
            is_default,
        },
        token: OAuthToken {
            access_token: "a".into(),
            refresh_token: Some("r".into()),
            expires_at: Utc::now() + Duration::seconds(3600),
            scopes: vec!["openid".into()],
            token_type: "Bearer".into(),
        },
    }
}

#[test]
fn persist_marks_single_default() {
    let dir = std::env::temp_dir().join(format!("gw-persist-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let storage = TokenStorage::with_path(dir.join("tokens.json"));

    persist(&storage, "first", make_stored("first", false), true).unwrap();
    persist(&storage, "second", make_stored("second", false), true).unwrap();

    let all = storage.load().unwrap();
    assert_eq!(all.len(), 2);
    assert!(!all["first"].metadata.is_default, "old default cleared");
    assert!(all["second"].metadata.is_default, "new entry is default");
}

#[test]
fn persist_in_project_dir_does_not_overwrite_user_credential() {
    // #8539: `setup --profile work` for another account, run in a project
    // directory, must not replace the user-level `work` credential.
    let dir = std::env::temp_dir().join(format!("gw-persist3-{}", uuid::Uuid::new_v4()));
    let user_path = dir.join("user").join("tokens.json");
    let project_path = dir.join("project").join("tokens.json");
    let bob = HashMap::from([("work".to_string(), make_stored("bob", true))]);
    TokenStorage::with_path(user_path.clone())
        .save(&bob)
        .unwrap();
    TokenStorage::with_path(project_path.clone())
        .save(&HashMap::new())
        .unwrap();
    let storage = TokenStorage::with_paths(user_path.clone(), Some(project_path.clone()));

    persist(&storage, "work", make_stored("alice", false), false).unwrap();

    let user = TokenStorage::with_path(user_path).load().unwrap();
    let project = TokenStorage::with_path(project_path).load().unwrap();
    assert_eq!(
        user["work"].metadata.email.as_deref(),
        Some("bob@example.com"),
        "the user-level credential must survive a consent made in a project dir"
    );
    assert_eq!(
        project["work"].metadata.email.as_deref(),
        Some("alice@example.com")
    );
}

/// A two-tier storage whose user store holds `work` = `user_work` and whose
/// project store is empty. Returns the storage and both paths.
fn project_dir_storage(
    label: &str,
    user_work: StoredToken,
) -> (TokenStorage, std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("gw-{label}-{}", uuid::Uuid::new_v4()));
    let user_path = dir.join("user").join("tokens.json");
    let project_path = dir.join("project").join("tokens.json");
    TokenStorage::with_path(user_path.clone())
        .save(&HashMap::from([("work".to_string(), user_work)]))
        .unwrap();
    TokenStorage::with_path(project_path.clone())
        .save(&HashMap::new())
        .unwrap();
    let storage = TokenStorage::with_paths(user_path.clone(), Some(project_path.clone()));
    (storage, user_path, project_path)
}

#[test]
fn persist_same_account_in_project_dir_updates_both_stores() {
    // #8539: a re-consent for the same account must not leave the old
    // user-level token serving every other directory.
    let (storage, user_path, project_path) =
        project_dir_storage("persist-same", make_stored("bob", true));
    let mut fresh = make_stored("bob", false);
    fresh.token.access_token = "fresh-consent".into();

    persist(&storage, "work", fresh, false).unwrap();

    let user = TokenStorage::with_path(user_path).load().unwrap();
    let project = TokenStorage::with_path(project_path).load().unwrap();
    assert_eq!(user["work"].token.access_token, "fresh-consent");
    assert_eq!(project["work"].token.access_token, "fresh-consent");
}

#[test]
fn persist_narrower_same_account_consent_replaces_wider_user_entry() {
    // #8539: an older, wider user entry must not outrank a deliberate
    // narrower re-consent for the same account.
    let mut wide = make_stored("bob", true);
    wide.metadata.created_at = Utc::now() - Duration::seconds(7200);
    wide.token.scopes = vec!["openid".into(), "email".into()];
    let (storage, _, _) = project_dir_storage("persist-narrow", wide);
    let mut narrow = make_stored("bob", false);
    narrow.token.access_token = "narrow-consent".into();

    persist(&storage, "work", narrow, false).unwrap();

    assert_eq!(
        storage.load().unwrap()["work"].token.access_token,
        "narrow-consent"
    );
}

#[test]
fn persist_false_does_not_steal_existing_default() {
    // Regression test: a second `setup` run with set_default=false (the
    // outcome of DefaultMode::Auto when a default already exists on a
    // different profile) must leave the existing default untouched.
    let dir = std::env::temp_dir().join(format!("gw-persist2-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let storage = TokenStorage::with_path(dir.join("tokens.json"));

    persist(&storage, "first", make_stored("first", false), true).unwrap();
    persist(&storage, "second", make_stored("second", false), false).unwrap();

    let all = storage.load().unwrap();
    assert_eq!(all.len(), 2);
    assert!(
        all["first"].metadata.is_default,
        "first must remain default — it was not stolen"
    );
    assert!(!all["second"].metadata.is_default);
}

#[test]
fn auto_sets_default_only_when_absent() {
    let existing: HashMap<String, StoredToken> = HashMap::new();
    assert!(should_set_default(DefaultMode::Auto, "first", &existing));
}

#[test]
fn auto_does_not_steal_existing_default() {
    let mut existing = HashMap::new();
    existing.insert("first".to_string(), make_stored("first", true));
    assert!(
        !should_set_default(DefaultMode::Auto, "second", &existing),
        "second account must not silently steal the default"
    );
}

#[test]
fn auto_keeps_default_on_reauth_of_default_profile() {
    let mut existing = HashMap::new();
    existing.insert("first".to_string(), make_stored("first", true));
    assert!(
        should_set_default(DefaultMode::Auto, "first", &existing),
        "re-authorizing the existing default profile should keep it default"
    );
}

#[test]
fn force_overrides_existing_default() {
    let mut existing = HashMap::new();
    existing.insert("first".to_string(), make_stored("first", true));
    assert!(should_set_default(DefaultMode::Force, "second", &existing));
}

#[test]
fn never_keeps_existing_default() {
    let existing: HashMap<String, StoredToken> = HashMap::new();
    assert!(!should_set_default(DefaultMode::Never, "first", &existing));
    let mut with_default = HashMap::new();
    with_default.insert("first".to_string(), make_stored("first", true));
    assert!(!should_set_default(
        DefaultMode::Never,
        "second",
        &with_default
    ));
}

#[test]
fn consent_prompt_url_is_identical_regardless_of_browser_mode() {
    // Item 3 contract: the --print-url (no-browser) path must show the
    // EXACT same consent URL as the auto-open path. The URL is built once
    // and only the browser-launch decision is gated by the flag, so the
    // rendered prompt embeds a byte-identical URL either way.
    let url = build_auth_url(
        "cid.apps.googleusercontent.com",
        "http://127.0.0.1:5000",
        "openid https://www.googleapis.com/auth/calendar",
        "CHALLENGE",
        "STATE",
    );
    let opened = consent_prompt_lines(&url, true, 300).join("\n");
    let printed = consent_prompt_lines(&url, false, 300).join("\n");

    assert!(
        opened.contains(&url),
        "auto-open prompt must embed the consent URL"
    );
    assert!(
        printed.contains(&url),
        "print-url prompt must embed the consent URL"
    );
    // The same URL appears in both — the flag never changes what is built.
    let extract = |s: &str| -> String {
        s.lines()
            .find(|l| l.contains(OAUTH_AUTH_URL))
            .unwrap_or_default()
            .to_string()
    };
    assert_eq!(
        extract(&opened),
        extract(&printed),
        "print-url URL must match the auto-open URL exactly"
    );
}

#[test]
fn consent_prompt_wording_differs_by_mode() {
    let url = "https://accounts.google.com/o/oauth2/v2/auth?x=1";
    let opened = consent_prompt_lines(url, true, 300).join("\n");
    let printed = consent_prompt_lines(url, false, 300).join("\n");
    assert!(
        opened.to_lowercase().contains("opening your browser"),
        "auto-open must announce the browser launch: {opened}"
    );
    assert!(
        !printed.to_lowercase().contains("opening your browser"),
        "print-url must NOT claim to open a browser: {printed}"
    );
    assert!(
        printed.to_lowercase().contains("open this url"),
        "print-url must instruct the user to open the URL: {printed}"
    );
}

// #10873: read-only consent checks the granted scopes against the preset.
/// Serve `scope` from a mock token endpoint and run the real code exchange
/// against it, so the test sees the response the way the consent flow does.
/// `None` omits the `scope` field from the response.
async fn granted_token(scope: Option<&str>) -> TokenResponse {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let mut body = serde_json::json!({
        "access_token": "at",
        "refresh_token": "rt",
        "expires_in": 3600,
        "token_type": "Bearer",
    });
    if let Some(scope) = scope {
        body["scope"] = scope.into();
    }
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;
    let creds = ClientCreds {
        client_id: "cid".into(),
        client_secret: "secret".into(),
    };
    let url = format!("{}/token", server.uri());
    exchange_code(
        &reqwest::Client::new(),
        &url,
        &creds,
        "code",
        "verifier",
        "http://127.0.0.1:1",
    )
    .await
    .unwrap()
}

/// A storage at a fresh temp path seeded with a full-scope default entry.
fn seeded_storage(label: &str) -> (TokenStorage, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("gw-{label}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("tokens.json");
    let storage = TokenStorage::with_path(path.clone());
    let mut full = make_stored(DEFAULT_PROFILE, true);
    full.token.scopes = OAUTH_SCOPES.iter().map(|s| s.to_string()).collect();
    storage
        .save(&HashMap::from([(DEFAULT_PROFILE.to_string(), full)]))
        .unwrap();
    (storage, path)
}

/// Why: a "read-only" profile must never be stored holding write authority.
/// What: Google grants the preset plus `gmail.modify` and `drive`; the
/// consent is refused, the error names both extras, and the token file is
/// byte-identical. The same grant still passes for the full preset.
/// Test: this test.
#[tokio::test]
async fn broader_readonly_grant_is_refused_and_store_unchanged() {
    let modify = "https://www.googleapis.com/auth/gmail.modify";
    let drive = "https://www.googleapis.com/auth/drive";
    let grant = format!("{} {modify} {drive}", READONLY_SCOPES.join(" "));
    let token = granted_token(Some(&grant)).await;
    let (storage, path) = seeded_storage("ro-broad");
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(&storage, "ro", ScopePreset::ReadOnly, None, &token, false)
        .unwrap_err()
        .to_string();

    assert!(err.contains("read-only consent refused"), "{err}");
    assert!(err.contains(modify) && err.contains(drive), "{err}");
    assert!(!err.contains("gmail.readonly"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
    check_granted_scopes(ScopePreset::Full, Some(&grant)).unwrap();
}

// #13118: readonly-calendar grant checks.
/// Why: a calendar profile that lost `calendar.readonly` at the consent
/// screen cannot read the calendar and must not be stored as if it could.
/// What: a grant of the five `readonly` scopes under `readonly-calendar` is
/// refused naming `calendar.readonly`, and the token file is byte-identical.
/// Test: this test.
#[tokio::test]
async fn readonly_calendar_grant_missing_calendar_is_refused_and_store_unchanged() {
    let token = granted_token(Some(&READONLY_SCOPES.join(" "))).await;
    let (storage, path) = seeded_storage("rc-missing");
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(
        &storage,
        "rc",
        ScopePreset::ReadOnlyCalendar,
        None,
        &token,
        false,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains("read-only consent refused"), "{err}");
    assert!(err.contains("calendar.readonly"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
    // The same five-scope grant is still the normal `readonly` consent.
    check_granted_scopes(ScopePreset::ReadOnly, Some(&READONLY_SCOPES.join(" "))).unwrap();
}

/// Why: a "read-only" calendar profile must never hold write authority.
/// What: all six scopes plus `calendar.events` is refused, names the extra
/// scope, and writes nothing.
/// Test: this test.
#[tokio::test]
async fn readonly_calendar_write_grant_is_refused_and_store_unchanged() {
    let events = "https://www.googleapis.com/auth/calendar.events";
    let grant = format!("{} {events}", READONLY_CALENDAR_SCOPES.join(" "));
    let token = granted_token(Some(&grant)).await;
    let (storage, path) = seeded_storage("rc-write");
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(
        &storage,
        "rc",
        ScopePreset::ReadOnlyCalendar,
        None,
        &token,
        false,
    )
    .unwrap_err()
    .to_string();

    assert!(err.contains(events), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
}

/// Why: the exact six-scope grant is the normal calendar consent.
/// What: stored with all six scopes, in any order; the default profile stays.
/// Test: this test.
#[tokio::test]
async fn exact_readonly_calendar_grant_is_stored() {
    let mut scopes = READONLY_CALENDAR_SCOPES.to_vec();
    scopes.reverse();
    let token = granted_token(Some(&scopes.join(" "))).await;
    let (storage, _path) = seeded_storage("rc-exact");

    store_consent(
        &storage,
        "rc",
        ScopePreset::ReadOnlyCalendar,
        None,
        &token,
        false,
    )
    .unwrap();

    let all = storage.load().unwrap();
    assert_eq!(all["rc"].token.scopes, scopes);
    assert!(all.contains_key(DEFAULT_PROFILE));
}

/// Why: like `readonly`, the calendar preset must not replace the default
/// profile's full-scope token.
/// What: no profile and the default profile name are both refused.
/// Test: this test.
#[test]
fn readonly_calendar_without_profile_is_refused() {
    for missing in [None, Some(DEFAULT_PROFILE)] {
        assert!(consent_profile(missing, ScopePreset::ReadOnlyCalendar).is_err());
    }
    assert_eq!(
        consent_profile(Some("rc"), ScopePreset::ReadOnlyCalendar).unwrap(),
        "rc"
    );
}

/// Why: a grant of exactly the preset is the normal read-only consent.
/// What: the preset's scopes, in a different order, are accepted and stored.
/// Test: this test.
#[tokio::test]
async fn exact_readonly_grant_is_stored() {
    let mut scopes = READONLY_SCOPES.to_vec();
    scopes.reverse();
    let token = granted_token(Some(&scopes.join(" "))).await;
    let (storage, _path) = seeded_storage("ro-exact");

    store_consent(&storage, "ro", ScopePreset::ReadOnly, None, &token, false).unwrap();

    let all = storage.load().unwrap();
    assert_eq!(all["ro"].token.scopes, scopes);
    assert!(all.contains_key(DEFAULT_PROFILE));
}

/// Why: with no profile, a read-only consent would replace the default
/// profile's full-scope token.
/// What: `ReadOnly` with no or a blank profile is refused and names
/// `--profile`; an explicit profile passes; `Full` keeps the default.
/// Test: this test.
#[test]
fn readonly_without_profile_is_refused() {
    // #10873: an explicit default profile is refused too, trimmed or not.
    for missing in [
        None,
        Some(""),
        Some("  "),
        Some(DEFAULT_PROFILE),
        Some(" gworkspace-mcp "),
    ] {
        let err = consent_profile(missing, ScopePreset::ReadOnly)
            .unwrap_err()
            .to_string();
        assert!(err.contains("--profile"), "{missing:?}: {err}");
    }
    assert_eq!(
        consent_profile(Some("ro"), ScopePreset::ReadOnly).unwrap(),
        "ro"
    );
    assert_eq!(
        consent_profile(None, ScopePreset::Full).unwrap(),
        DEFAULT_PROFILE
    );
}

// #10873: an absent or blank granted scope must not pass as read-only.
/// Why: with no granted `scope`, the stored token would record the requested
/// set, or `[]`, which the read-only guard treats as a full profile.
/// What: the token response omits `scope`; the read-only consent is refused,
/// the error says Google returned no granted scopes, and the token file is
/// byte-identical. The full preset still accepts the response.
/// Test: this test.
#[tokio::test]
async fn absent_scope_readonly_grant_is_refused() {
    assert_no_scope_refused(granted_token(None).await, "ro-absent").await;
}

/// Why: `"scope": ""` is a blank grant, not a read-only one.
/// What: as `absent_scope_readonly_grant_is_refused`, with an empty `scope`.
/// Test: this test.
#[tokio::test]
async fn empty_scope_readonly_grant_is_refused() {
    assert_no_scope_refused(granted_token(Some("")).await, "ro-empty").await;
}

/// Assert a read-only consent of `token` is refused for naming no granted
/// scope and leaves the token file unchanged.
async fn assert_no_scope_refused(token: TokenResponse, label: &str) {
    let (storage, path) = seeded_storage(label);
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(&storage, "ro", ScopePreset::ReadOnly, None, &token, false)
        .unwrap_err()
        .to_string();

    assert!(err.contains("Google returned no granted scopes"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
    check_granted_scopes(ScopePreset::Full, token.scope.as_deref()).unwrap();
}

// #14744: the personal preset's consent checks and new-host consent.
/// Why: the personal preset must never store `gmail.settings.basic`, the one
/// scope it drops from the full set.
/// What: Google grants the full default set under `personal`; the consent is
/// refused naming that scope, and the token file is byte-identical.
/// Test: this test.
#[tokio::test]
async fn personal_grant_with_settings_basic_is_refused_and_store_unchanged() {
    let token = granted_token(Some(&OAUTH_SCOPES.join(" "))).await;
    let (storage, path) = seeded_storage("personal-settings");
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(&storage, "p", ScopePreset::Personal, None, &token, false)
        .unwrap_err()
        .to_string();

    assert!(err.contains("personal consent refused"), "{err}");
    assert!(err.contains(GMAIL_SETTINGS_BASIC_SCOPE), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
}

/// Why: a personal profile that lost a scope at the consent screen is not
/// the exact set the preset promises.
/// What: the preset without `drive` is refused naming `drive`; nothing is
/// written.
/// Test: this test.
#[tokio::test]
async fn personal_grant_missing_a_scope_is_refused_and_store_unchanged() {
    let drive = "https://www.googleapis.com/auth/drive";
    let partial: Vec<&str> = ScopePreset::Personal
        .scopes()
        .iter()
        .copied()
        .filter(|s| *s != drive)
        .collect();
    let token = granted_token(Some(&partial.join(" "))).await;
    let (storage, path) = seeded_storage("personal-missing");
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(&storage, "p", ScopePreset::Personal, None, &token, false)
        .unwrap_err()
        .to_string();

    assert!(
        err.contains("did not grant scopes the personal preset needs"),
        "{err}"
    );
    assert!(err.contains(drive), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
}

/// Why: an unreadable (absent) granted-scope list must fail closed, not be
/// stored as the requested set.
/// What: the token response omits `scope`; the personal consent is refused
/// and the token file is byte-identical.
/// Test: this test.
#[tokio::test]
async fn absent_scope_personal_grant_is_refused() {
    let token = granted_token(None).await;
    let (storage, path) = seeded_storage("personal-absent");
    let before = std::fs::read(&path).unwrap();

    let err = store_consent(&storage, "p", ScopePreset::Personal, None, &token, false)
        .unwrap_err()
        .to_string();

    assert!(err.contains("Google returned no granted scopes"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "store must be unchanged"
    );
}

/// Why: the exact personal grant is the normal consent.
/// What: stored with the preset's scopes; the default profile stays.
/// Test: this test.
#[tokio::test]
async fn exact_personal_grant_is_stored() {
    let scopes = ScopePreset::Personal.scopes();
    let token = granted_token(Some(&scopes.join(" "))).await;
    let (storage, _path) = seeded_storage("personal-exact");

    store_consent(&storage, "p", ScopePreset::Personal, None, &token, false).unwrap();

    let all = storage.load().unwrap();
    assert_eq!(all["p"].token.scopes, scopes);
    assert!(all.contains_key(DEFAULT_PROFILE));
}

/// Why: with no profile, a personal consent would replace the default
/// profile's full-scope token with a narrower one.
/// What: no, blank and default profile names are refused naming `--profile`;
/// an explicit profile passes.
/// Test: this test.
#[test]
fn personal_without_profile_is_refused() {
    for missing in [None, Some("  "), Some(DEFAULT_PROFILE)] {
        let err = consent_profile(missing, ScopePreset::Personal)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("a personal consent needs its own profile"),
            "{missing:?}: {err}"
        );
        assert!(err.contains("--profile"), "{missing:?}: {err}");
    }
    assert_eq!(
        consent_profile(Some("personal"), ScopePreset::Personal).unwrap(),
        "personal"
    );
}

/// Why: on a new host the preset must produce one browser consent for its
/// exact scopes, and mint its own token rather than copy one (#14744).
/// What: an isolated HOME holds only a fake per-profile OAuth client and no
/// token store. `run_consent_with` runs without a browser and a short
/// timeout; the consent URL is handed out once, carries exactly the personal
/// scope string, the run times out with no redirect, and no token file exists
/// afterwards. No request leaves the loopback interface.
/// Test: this test.
#[tokio::test]
#[serial_test::serial]
async fn personal_consent_on_new_host_asks_once_and_copies_no_token() {
    use crate::api::auth::test_support::{EnvGuard, fresh_temp_home};

    let _sandbox = trusty_common::credentials::test_sandbox::CredentialSandbox::enter();
    let _guard = EnvGuard::capture(&[
        "HOME",
        "GOOGLE_OAUTH_CLIENT_ID",
        "GOOGLE_OAUTH_CLIENT_SECRET",
    ]);
    let home = fresh_temp_home("personal-new-host");
    // SAFETY: #[serial]; the guard restores every var on drop.
    unsafe {
        std::env::remove_var("GOOGLE_OAUTH_CLIENT_ID");
        std::env::remove_var("GOOGLE_OAUTH_CLIENT_SECRET");
        std::env::set_var("HOME", &home);
    }
    let client = crate::api::auth::oauth::profile_client_path("personal").unwrap();
    std::fs::create_dir_all(client.parent().unwrap()).unwrap();
    std::fs::write(
        &client,
        r#"{"client_id":"fake-id","client_secret":"fake-secret"}"#,
    )
    .unwrap();
    let tokens = home.join(".gworkspace-mcp").join("tokens.json");
    let storage = TokenStorage::with_path(tokens.clone());

    let urls = std::cell::RefCell::new(Vec::<String>::new());
    let err = run_consent_with(
        &storage,
        "personal",
        DefaultMode::Never,
        false,
        ScopePreset::Personal,
        std::time::Duration::from_millis(200),
        |url| urls.borrow_mut().push(url.to_string()),
    )
    .await
    .unwrap_err()
    .to_string();

    let urls = urls.into_inner();
    assert_eq!(urls.len(), 1, "one consent URL: {urls:?}");
    let scope = ScopePreset::Personal.scope_string();
    assert!(urls[0].contains(&format!("scope={}", pkce::percent_encode(&scope))));
    assert!(urls[0].contains("prompt=consent"));
    assert!(!urls[0].contains("gmail.settings.basic"), "{}", urls[0]);
    assert!(err.contains("timed out"), "{err}");
    assert!(!tokens.exists(), "no token may be written or copied");
}
