//! Key mode: Bedrock inference on the one dedicated key chain, the SSO
//! sign-in beside it (owner ruling: an inference-only key, OAuth for
//! everything else).
//!
//! Every key file here is a FAKE, written under a temp home; no real key is
//! read. Bedrock and STS are the [`Inner`] stand-in; SSO-OIDC is [`FakeOidc`].

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Duration;

use super::gate_tests::{Inner, request};
use super::{FakeOidc, Fixture, grant, private_dir, t0, token};
use crate::aws_signin::aws_files::{parse, parse_redacted, resolve_key_chain};
use crate::aws_signin::channel::FlowOutcome;
use crate::aws_signin::flow::OwnerStart;
use crate::aws_signin::gate::{Scope, is_sign_in_needed, wrap_key_mode, wrap_scoped};
use crate::aws_signin::isolation::{
    EnvRead, Isolated, SignIn, cache_dir_in, check, check_inference, check_sign_in, pinned_env,
};
use crate::aws_signin::oidc::OidcError;
use crate::aws_signin::settings::{SelfStart, parse as parse_settings};
use crate::aws_signin::{SignInError, SignInSettings};

const FAKE_ID: &str = "AKIDFAKEKEYMODE0000";
const FAKE_SECRET: &str = "fake-secret-key-mode-not-real";
const MODEL: &str = "bedrock/us.anthropic.claude-haiku-4-5-20251001-v1:0";

const KEY_CONFIG: &str = "\
[profile assistants-user]
region = us-east-1

[profile assistants]
role_arn = arn:aws:iam::000000000000:role/bedrock-invoke
source_profile = assistants-user
role_session_name = assistants
region = us-east-1

[profile assistants-sso]
sso_session = assistants
sso_account_id = 000000000000
sso_role_name = BedrockInvoke

[sso-session assistants]
sso_start_url = https://portal.example.invalid/start
sso_region = us-east-1
";

fn key_file() -> String {
    format!(
        "[assistants-user]\naws_access_key_id = {FAKE_ID}\naws_secret_access_key = {FAKE_SECRET}\n"
    )
}

struct MapEnv(HashMap<String, String>);

impl EnvRead for MapEnv {
    fn var(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

/// An isolated home, an owner home, and a 0700 AWS directory with a FAKE
/// 0600 key file.
struct KeyLayout {
    _root: tempfile::TempDir,
    home: PathBuf,
    owner: PathBuf,
    aws: PathBuf,
    settings: SignInSettings,
}

impl KeyLayout {
    fn new(config: &str, credentials: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = private_dir(&root.path().join("isolated-home"));
        let owner = private_dir(&root.path().join("owner-home"));
        let aws = private_dir(&root.path().join("aws-assistants"));
        std::fs::write(aws.join("config"), config).expect("config");
        std::fs::write(aws.join("credentials"), credentials).expect("fake key file");
        set_mode(&aws.join("credentials"), 0o600);
        let settings = SignInSettings {
            config_file: aws.join("config"),
            credentials_file: aws.join("credentials"),
            profile: "assistants".into(),
            session_hours: 168,
            self_start: SelfStart::Notify,
            key_profile: Some("assistants-user".into()),
            role_name: Some("bedrock-invoke".into()),
            sso_profile: Some("assistants-sso".into()),
            models: vec![MODEL.trim_start_matches("bedrock/").into()],
        };
        Self {
            _root: root,
            home,
            owner,
            aws,
            settings,
        }
    }

    fn env(&self) -> MapEnv {
        let mut vars = HashMap::new();
        for (name, value) in pinned_env(&self.settings) {
            vars.insert(name.to_owned(), value.display().to_string());
        }
        vars.insert("HOME".into(), self.home.display().to_string());
        MapEnv(vars)
    }

    fn check(&self) -> Result<Isolated, SignInError> {
        check(&self.settings, &self.env(), Some(&self.owner))
    }

    fn sign_in(&self) -> Result<SignIn, SignInError> {
        check_sign_in(&self.settings, &self.env(), Some(&self.owner))
    }

    fn inference(&self) -> Result<Option<Vec<String>>, SignInError> {
        check_inference(&self.settings, &self.env(), Some(&self.owner))
    }
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
}

fn refusal_text(result: Result<impl std::fmt::Debug, SignInError>) -> String {
    let err = result.expect_err("refused");
    let text = err.to_string();
    assert!(
        !text.contains(FAKE_ID) && !text.contains(FAKE_SECRET),
        "{text}"
    );
    text
}

#[test]
fn the_inference_chain_resolves_from_the_one_key_profile() {
    let layout = KeyLayout::new(KEY_CONFIG, &key_file());

    let isolated = layout.check().expect("isolated");

    assert_eq!(
        isolated.key_chain,
        Some(vec!["assistants".to_owned(), "assistants-user".to_owned()])
    );
    assert_eq!(
        isolated.session.name, "assistants",
        "the sign-in stays separate"
    );
    let home = std::fs::canonicalize(&layout.home).expect("home");
    assert!(
        isolated.cache_file.starts_with(&home),
        "the cache sits under the isolated home"
    );
    let left = std::fs::read_to_string(layout.aws.join("credentials")).expect("still there");
    assert_eq!(left, key_file(), "never changed");
}

#[test]
fn a_redacted_parse_holds_no_key_value() {
    let sections = parse_redacted(&key_file());
    let keys = &sections["assistants-user"];
    assert_eq!(keys["aws_access_key_id"], "set");
    assert!(!format!("{sections:?}").contains(FAKE_SECRET));
    let empty = parse_redacted("[assistants-user]\naws_access_key_id =\naws_secret_access_key =\n");
    let text = refusal_text(resolve_key_chain(
        &parse(KEY_CONFIG),
        &empty,
        "assistants",
        "assistants-user",
        "bedrock-invoke",
    ));
    assert!(text.contains("not provisioned"), "{text}");
}

#[test]
fn a_static_key_anywhere_else_is_refused() {
    let pair = format!("aws_access_key_id = {FAKE_ID}\naws_secret_access_key = {FAKE_SECRET}\n");
    let other_profile = format!("{}[elsewhere]\n{pair}", key_file());
    let in_config = format!("{KEY_CONFIG}\n[profile assistants-user-extra]\n{pair}");
    let session_token = format!("{}aws_session_token = fake\n", key_file());
    let plain = key_file();
    let on_the_role = format!("[assistants]\n{pair}");
    let cases: [(&str, &str, &str); 4] = [
        (KEY_CONFIG, &other_profile, "elsewhere"),
        (&in_config, &plain, "config"),
        (KEY_CONFIG, &session_token, "aws_session_token"),
        (KEY_CONFIG, &on_the_role, "assistants"),
    ];
    for (config, credentials, named) in cases {
        let layout = KeyLayout::new(config, credentials);
        let text = refusal_text(layout.check());
        assert!(text.contains(named), "{named}: {text}");
    }
    // Without key mode the same key file is refused outright.
    let mut layout = KeyLayout::new(KEY_CONFIG, &key_file());
    layout.settings.key_profile = None;
    layout.settings.sso_profile = None;
    layout.settings.profile = "assistants-sso".into();
    assert!(refusal_text(layout.check()).contains("aws_access_key_id"));
}

#[test]
fn the_key_chain_has_one_shape() {
    let sso_on_role = KEY_CONFIG.replace(
        "role_session_name = assistants",
        "role_session_name = assistants\nsso_session = assistants",
    );
    let other_source = KEY_CONFIG.replace(
        "source_profile = assistants-user",
        "source_profile = assistants-sso",
    );
    for config in [sso_on_role, other_source] {
        let text = refusal_text(resolve_key_chain(
            &parse(&config),
            &parse_redacted(&key_file()),
            "assistants",
            "assistants-user",
            "bedrock-invoke",
        ));
        assert!(text.contains("assistants"), "{text}");
    }
}

#[test]
fn a_wide_key_file_or_directory_is_refused_before_it_is_read() {
    let layout = KeyLayout::new(KEY_CONFIG, &key_file());
    set_mode(&layout.aws.join("credentials"), 0o640);
    assert!(matches!(
        layout.check(),
        Err(SignInError::InsecurePermissions { .. })
    ));
    set_mode(&layout.aws.join("credentials"), 0o600);
    set_mode(&layout.aws, 0o750);
    assert!(matches!(
        layout.check(),
        Err(SignInError::InsecurePermissions { .. })
    ));
    set_mode(&layout.aws, 0o700);
    layout.check().expect("owner-only again");
}

#[test]
fn key_mode_needs_its_sso_profile_and_models() {
    let base = "[aws_signin]\nconfig_file = \"/i/config\"\ncredentials_file = \"/i/credentials\"\n\
        profile = \"assistants\"\nrole_name = \"bedrock-invoke\"\n";
    let ok = format!(
        "{base}key_profile = \"assistants-user\"\nsso_profile = \"assistants-sso\"\nmodels = [\"m\"]\n"
    );
    assert!(parse_settings(&ok).expect("parses").is_some());
    let no_role = ok.replace("role_name = \"bedrock-invoke\"\n", "");
    let other_arn = ok.replace("\"bedrock-invoke\"", "\"x/bedrock-invoke\"");
    for bad in [no_role, other_arn] {
        assert!(
            matches!(parse_settings(&bad), Err(SignInError::Settings(_))),
            "{bad}"
        );
    }
    for bad in [
        format!("{base}key_profile = \"assistants-user\"\nmodels = [\"m\"]\n"),
        format!("{base}key_profile = \"assistants-user\"\nsso_profile = \"assistants-sso\"\n"),
        format!(
            "{base}key_profile = \"assistants\"\nsso_profile = \"assistants-sso\"\nmodels = [\"m\"]\n"
        ),
        format!("{base}sso_profile = \"assistants-sso\"\n"),
    ] {
        assert!(
            matches!(parse_settings(&bad), Err(SignInError::Settings(_))),
            "{bad}"
        );
    }
}

fn key_scope() -> Scope {
    Scope {
        key_mode: true,
        models: vec![MODEL.trim_start_matches("bedrock/").into()],
    }
}

async fn until(what: impl Fn() -> bool) {
    for _ in 0..300 {
        if what() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the background sign-in check did not finish");
}

#[tokio::test]
async fn inference_works_with_oauth_unavailable() {
    let oidc = FakeOidc::plain();
    *oidc.start_answer.lock().expect("lock") = Err(OidcError::Transport("no network".into()));
    let fx = Fixture::with_oidc(SelfStart::StartDeviceCode, oidc);
    let inner = Inner::ok();
    let gated = wrap_scoped(inner.clone(), Ok(fx.keeper()), key_scope());

    gated
        .chat(&request(MODEL))
        .await
        .expect("the key chain signs it");
    gated
        .chat(&request(MODEL))
        .await
        .expect("again, with no sign-in");

    assert_eq!(inner.calls(), 2, "both calls reached Bedrock");
    until(|| fx.board().lapsed).await;
    assert_eq!(FakeOidc::count(&fx.oidc.refreshes), 0);
}

#[tokio::test]
async fn a_model_outside_the_scope_is_refused_before_any_call() {
    let fx = Fixture::new(SelfStart::Off);
    let inner = Inner::ok();
    let gated = wrap_scoped(inner.clone(), Ok(fx.keeper()), key_scope());

    let err = gated
        .chat(&request("bedrock/us.anthropic.claude-sonnet-4-6"))
        .await
        .expect_err("another model");

    assert!(
        err.to_string()
            .contains("outside the assistants' inference scope"),
        "{err}"
    );
    assert!(!err.is_retryable() && !is_sign_in_needed(&err));
    assert_eq!(inner.calls(), 0, "no network call");
    assert!(key_scope().admits(MODEL.trim_start_matches("bedrock/")));
    assert!(Scope::default().admits("bedrock/anything"));
}

#[tokio::test]
async fn an_unisolated_key_mode_refuses_inference() {
    let fx = Fixture::new(SelfStart::Off);
    let inner = Inner::ok();
    let gated = wrap_key_mode(
        inner.clone(),
        Err("AWS sign-in isolation refused: test".into()),
        Ok(fx.keeper()),
        key_scope().models,
    );

    let err = gated.chat(&request(MODEL)).await.expect_err("not isolated");

    assert!(err.to_string().contains("Bedrock is not called"), "{err}");
    assert!(!err.is_retryable());
    assert_eq!(inner.calls(), 0);
}

// Red first: at 52b62e9bd1 `ta aws-sign-in` built its keeper through the full
// check, whose key-file checks (isolation.rs:131-142) ran before the sign-in
// checks, so both cases below refused the owner's sign-in.
#[test]
fn the_sign_in_survives_a_wide_or_missing_key() {
    let layout = KeyLayout::new(KEY_CONFIG, &key_file());
    set_mode(&layout.aws.join("credentials"), 0o644);
    assert!(matches!(
        layout.check(),
        Err(SignInError::InsecurePermissions { .. })
    ));
    let sign_in = layout
        .sign_in()
        .expect("the sign-in does not read the key file");
    assert_eq!(sign_in.session.name, "assistants");

    std::fs::write(
        layout.aws.join("credentials"),
        "[elsewhere]\nregion = us-east-1\n",
    )
    .expect("no key");
    set_mode(&layout.aws.join("credentials"), 0o600);
    assert!(layout.inference().is_err(), "no key, no inference");
    layout.sign_in().expect("the owner can still sign in");
}

// Red first: at 52b62e9bd1 `GatedAdapter::admit` refused on a keeper error
// (gate.rs:115, `let keeper = self.keeper.as_ref().map_err(...)?`) before its
// key-mode branch, so a broken sign-in stopped every key-mode call.
#[tokio::test]
async fn inference_survives_a_broken_sign_in() {
    let no_session = KEY_CONFIG.replace("[sso-session assistants]", "[unused]");
    let layout = KeyLayout::new(&no_session, &key_file());
    assert!(layout.sign_in().is_err(), "the sign-in is broken");
    assert!(layout.inference().expect("inference is isolated").is_some());

    let layout = KeyLayout::new(KEY_CONFIG, &key_file());
    let cache = private_dir(&cache_dir_in(&layout.home));
    std::fs::write(cache.join("stray.json"), "{}").expect("a stray cache file");
    set_mode(&cache.join("stray.json"), 0o644);
    assert!(matches!(
        layout.sign_in(),
        Err(SignInError::InsecurePermissions { .. })
    ));
    assert!(
        layout
            .inference()
            .expect("the cache is not inference's")
            .is_some()
    );

    let inner = Inner::ok();
    let gated = wrap_key_mode(
        inner.clone(),
        Ok(()),
        Err("AWS sign-in isolation refused: broken".into()),
        key_scope().models,
    );
    gated
        .chat(&request(MODEL))
        .await
        .expect("no sign-in state stops it");
    gated.chat(&request(MODEL)).await.expect("again");
    assert_eq!(inner.calls(), 2);
}

// Red first: at 52b62e9bd1 the credentials file was checked for the six
// refused keys only and only `[key_profile]` was read (aws_files.rs:244-329),
// so each override below passed.
#[test]
fn a_credentials_file_cannot_change_the_chain() {
    let overrides = [
        (
            "[assistants]\nrole_arn = arn:aws:iam::000000000000:role/other\n",
            "role_arn",
        ),
        (
            "[assistants]\nsource_profile = assistants-sso\n",
            "source_profile",
        ),
        ("[assistants-sso]\nsso_role_name = Other\n", "sso_role_name"),
        (
            "[assistants-user]\ncredential_process = /bin/true\n",
            "credential_process",
        ),
        ("[elsewhere]\nregion = us-east-1\n", "elsewhere"),
    ];
    for (extra, named) in overrides {
        let layout = KeyLayout::new(KEY_CONFIG, &format!("{}{extra}", key_file()));
        let text = refusal_text(layout.inference());
        assert!(text.contains(named), "{named}: {text}");
    }
    let other_role = KEY_CONFIG.replace("role/bedrock-invoke", "role/bedrock-invoke-admin");
    let text = refusal_text(KeyLayout::new(&other_role, &key_file()).inference());
    assert!(
        text.contains("must assume role `bedrock-invoke` exactly"),
        "{text}"
    );

    let mut layout = KeyLayout::new(KEY_CONFIG, "[assistants-sso]\nsso_role_name = Other\n");
    layout.settings.key_profile = None;
    layout.settings.role_name = None;
    layout.settings.sso_profile = None;
    layout.settings.profile = "assistants-sso".into();
    assert!(refusal_text(layout.check()).contains("sso_role_name"));
}

#[tokio::test]
async fn the_sign_in_recovers_on_its_own_beside_the_key_path() {
    let fx = Fixture::new(SelfStart::Notify);
    fx.oidc.script_polls(vec![
        Err(OidcError::AuthorizationPending),
        Ok(grant("new-access", Some("r"))),
    ]);
    fx.seed(&token(t0() - Duration::minutes(1), false));
    let keeper = fx.keeper();
    let inner = Inner::ok();
    let gated = wrap_scoped(inner.clone(), Ok(Arc::clone(&keeper)), key_scope());

    gated
        .chat(&request(MODEL))
        .await
        .expect("inference does not wait on the sign-in");
    until(|| !fx.channel.kinds().is_empty()).await;
    assert_eq!(fx.channel.kinds(), vec!["sign_in_needed"], "one notice");
    assert!(fx.board().lapsed);

    let started = keeper.start_by_owner().await.expect("owner start");
    assert!(
        matches!(started, OwnerStart::Ran(FlowOutcome::SignedIn)),
        "{started:?}"
    );
    assert!(!fx.board().lapsed);
    assert_eq!(fx.cached().expect("new token").access_token, "new-access");
    gated
        .chat(&request(MODEL))
        .await
        .expect("still on the key chain");
    assert_eq!(inner.calls(), 2);
}
