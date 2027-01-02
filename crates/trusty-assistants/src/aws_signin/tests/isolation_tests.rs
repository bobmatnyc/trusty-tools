//! The isolated AWS files, the profile chain, and the HOME-scoped token
//! cache (Db3).

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};

use super::{Fixture, grant, private_dir};
use crate::aws_signin::aws_files::{parse, resolve};
use crate::aws_signin::isolation::{EnvRead, cache_dir_in, check, pinned_env};
use crate::aws_signin::keeper::Freshness;
use crate::aws_signin::oidc::OidcError;
use crate::aws_signin::settings::SelfStart;
use crate::aws_signin::{SignInError, SignInSettings, check_declared};

const SSO_CONFIG: &str = "\
# isolated config
[profile assistants]
sso_session = assistants
sso_account_id = 000000000000
sso_role_name = BedrockInvoke
region = us-east-1

[sso-session assistants]
sso_start_url = https://portal.example.invalid/start
sso_region = us-east-1
sso_registration_scopes = sso:account:access
";

const ROLE_CONFIG: &str = "\
[profile assistants]
role_arn = arn:aws:iam::000000000000:role/bedrock-invoke
source_profile = signin
region = us-east-1

[profile signin]
sso_session = assistants
sso_account_id = 000000000000
sso_role_name = Base

[sso-session assistants]
sso_start_url = https://portal.example.invalid/start
sso_region = us-east-1
";

struct MapEnv(HashMap<String, String>);

impl EnvRead for MapEnv {
    fn var(&self, name: &str) -> Option<String> {
        self.0.get(name).cloned()
    }
}

/// An isolated home, an owner home, and the isolated AWS files.
struct Layout {
    _root: tempfile::TempDir,
    home: PathBuf,
    owner: PathBuf,
    settings: SignInSettings,
}

impl Layout {
    fn new(config: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let home = private_dir(&root.path().join("isolated-home"));
        let owner = private_dir(&root.path().join("owner-home"));
        let aws = private_dir(&root.path().join("aws-assistants"));
        std::fs::write(aws.join("config"), config).expect("config");
        let settings = SignInSettings {
            config_file: aws.join("config"),
            credentials_file: aws.join("credentials-none"),
            profile: "assistants".into(),
            session_hours: 168,
            self_start: SelfStart::StartDeviceCode,
            key_profile: None,
            role_name: None,
            sso_profile: None,
            models: Vec::new(),
        };
        Self {
            _root: root,
            home,
            owner,
            settings,
        }
    }

    fn env(&self, home: &Path) -> MapEnv {
        let mut vars = HashMap::new();
        for (name, value) in pinned_env(&self.settings) {
            vars.insert(name.to_owned(), value.display().to_string());
        }
        vars.insert("HOME".into(), home.display().to_string());
        MapEnv(vars)
    }

    fn check_with(
        &self,
        env: &MapEnv,
    ) -> Result<crate::aws_signin::isolation::Isolated, SignInError> {
        check(&self.settings, env, Some(&self.owner))
    }
}

fn isolation_refused(result: Result<impl std::fmt::Debug, SignInError>) -> String {
    match result {
        Err(SignInError::Isolation(reason)) => reason,
        other => panic!("expected an isolation refusal, got {other:?}"),
    }
}

#[test]
fn the_parser_reads_sections_and_skips_comments() {
    let sections = parse("; c\n[profile  a]\nKey = v = w\n  nested = x\n# c\n[b]\nk=1\n");
    assert_eq!(sections["profile a"]["key"], "v = w");
    assert!(!sections["profile a"].contains_key("nested"));
    assert_eq!(sections["b"]["k"], "1");
}

#[test]
fn an_sso_session_profile_resolves() {
    let resolved = resolve(&parse(SSO_CONFIG), &parse(""), "assistants").expect("resolves");
    assert_eq!(resolved.chain, vec!["assistants".to_owned()]);
    assert_eq!(resolved.session.name, "assistants");
    assert_eq!(resolved.session.region, "us-east-1");
    assert_eq!(
        resolved.session.scopes,
        vec!["sso:account:access".to_owned()]
    );
}

#[test]
fn a_role_chain_over_an_sso_profile_resolves() {
    let resolved = resolve(&parse(ROLE_CONFIG), &parse(""), "assistants").expect("resolves");
    assert_eq!(
        resolved.chain,
        vec!["assistants".to_owned(), "signin".to_owned()]
    );
    assert_eq!(resolved.session.name, "assistants");
}

#[test]
fn every_outside_credential_is_refused() {
    let key_in_config = format!("{SSO_CONFIG}\n[profile other]\naws_access_key_id = AKIDEXAMPLE\n");
    let process = SSO_CONFIG.replace(
        "region = us-east-1\n\n",
        "credential_process = /bin/true\n\n",
    );
    let default = format!("[default]\nregion = us-east-1\n{SSO_CONFIG}");
    let legacy = "[profile assistants]\nsso_start_url = https://x.invalid\nsso_region = us-east-1\n\
                  sso_account_id = 0\nsso_role_name = r\n";
    let no_session = SSO_CONFIG.replace("[sso-session assistants]", "[sso-session other]");
    let no_source = "[profile assistants]\nrole_arn = arn:aws:iam::0:role/r\n";
    let cycle = "[profile assistants]\nrole_arn = r\nsource_profile = b\n\
                 [profile b]\nrole_arn = r\nsource_profile = assistants\n";
    let cases: [(&str, &str, &str); 8] = [
        ("static key in config", key_in_config.as_str(), ""),
        (
            "static key in credentials",
            SSO_CONFIG,
            "[assistants]\naws_secret_access_key = x\n",
        ),
        ("credential_process", process.as_str(), ""),
        ("[default]", default.as_str(), ""),
        ("legacy sso_start_url", legacy, ""),
        ("missing sso-session", no_session.as_str(), ""),
        ("role_arn without source_profile", no_source, ""),
        ("cycle", cycle, ""),
    ];
    for (case, config, credentials) in cases {
        let result = resolve(&parse(config), &parse(credentials), "assistants");
        let reason = isolation_refused(result);
        assert!(
            !reason.contains("AKIDEXAMPLE"),
            "{case}: a value leaked: {reason}"
        );
    }
    let missing = resolve(&parse(SSO_CONFIG), &parse(""), "elsewhere");
    assert!(isolation_refused(missing).contains("not defined in the isolated AWS config"));
}

#[test]
fn the_cache_resolves_under_the_isolated_home() {
    let layout = Layout::new(SSO_CONFIG);

    let isolated = layout
        .check_with(&layout.env(&layout.home))
        .expect("isolated");

    let home = std::fs::canonicalize(&layout.home).expect("canonical");
    let owner = std::fs::canonicalize(&layout.owner).expect("canonical");
    assert_eq!(isolated.cache_dir, cache_dir_in(&home));
    assert!(
        isolated.cache_file.starts_with(&home),
        "{:?}",
        isolated.cache_file
    );
    assert!(
        !isolated.cache_file.starts_with(&owner),
        "never under the owner's home"
    );
    assert!(!isolated.cache_dir.starts_with(owner.join(".aws")));
}

#[test]
fn the_owners_home_is_refused() {
    let layout = Layout::new(SSO_CONFIG);
    let reason = isolation_refused(layout.check_with(&layout.env(&layout.owner)));
    assert!(reason.contains("owner's home"), "{reason}");

    // Isolated files inside the owner's `~/.aws` are refused too.
    let mut inside = Layout::new(SSO_CONFIG);
    let owner_aws = private_dir(&inside.owner.join(".aws"));
    std::fs::write(owner_aws.join("config"), SSO_CONFIG).expect("config");
    inside.settings.config_file = owner_aws.join("config");
    let reason = isolation_refused(inside.check_with(&inside.env(&inside.home)));
    assert!(reason.contains("owner's `~/.aws`"), "{reason}");

    // An owner home that cannot be read refuses too (fail closed).
    let result = check(&layout.settings, &layout.env(&layout.home), None);
    isolation_refused(result);
}

#[test]
fn an_unpinned_or_static_key_env_is_refused() {
    let layout = Layout::new(SSO_CONFIG);
    let cases: [(&str, Option<&str>); 4] = [
        ("AWS_CONFIG_FILE", None),
        (
            "AWS_SHARED_CREDENTIALS_FILE",
            Some("/elsewhere/credentials"),
        ),
        ("AWS_ACCESS_KEY_ID", Some("AKIDEXAMPLE")),
        ("AWS_PROFILE", Some("other")),
    ];
    for (name, value) in cases {
        let mut env = layout.env(&layout.home);
        match value {
            Some(value) => env.0.insert(name.into(), value.into()),
            None => env.0.remove(name),
        };
        let reason = isolation_refused(layout.check_with(&env));
        assert!(reason.contains(name), "{name}: {reason}");
        assert!(!reason.contains("AKIDEXAMPLE"), "{name}: a value leaked");
    }
}

#[test]
fn a_wide_home_or_cache_is_refused() {
    let layout = Layout::new(SSO_CONFIG);
    let set = |path: &Path, mode: u32| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    };
    let wide = |result: Result<_, SignInError>| {
        assert!(
            matches!(result, Err(SignInError::InsecurePermissions { .. })),
            "{result:?}"
        );
    };

    set(&layout.home, 0o755);
    wide(layout.check_with(&layout.env(&layout.home)));
    set(&layout.home, 0o700);

    let cache = private_dir(&cache_dir_in(&layout.home));
    set(&cache, 0o755);
    wide(layout.check_with(&layout.env(&layout.home)));
    set(&cache, 0o700);

    let file = cache.join("0000.json");
    std::fs::write(&file, "{}").expect("a cache file");
    set(&file, 0o644);
    wide(layout.check_with(&layout.env(&layout.home)));
    set(&file, 0o600);
    layout
        .check_with(&layout.env(&layout.home))
        .expect("owner-only passes");
}

#[test]
fn the_pinned_env_names_the_isolated_files() {
    let layout = Layout::new(SSO_CONFIG);
    let [(config, config_path), (credentials, credentials_path)] = pinned_env(&layout.settings);
    assert_eq!(
        (config, credentials),
        ("AWS_CONFIG_FILE", "AWS_SHARED_CREDENTIALS_FILE")
    );
    assert_eq!(config_path, layout.settings.config_file);
    assert_eq!(
        credentials_path,
        layout
            .settings
            .config_file
            .with_file_name("credentials-none")
    );
}

#[test]
fn a_declared_profile_other_than_the_settings_is_refused() {
    let layout = Layout::new(SSO_CONFIG);
    check_declared(&layout.settings, Some("assistants")).expect("the same profile");
    isolation_refused(check_declared(&layout.settings, Some("owner-admin")));
    isolation_refused(check_declared(&layout.settings, None));
}

/// A FAKE old key file, in a temp home only; never a real one.
const FAKE_KEY_FILE: &str =
    "[old-user]\naws_access_key_id = AKIDFAKEFAKEFAKE\naws_secret_access_key = fake-secret\n";

#[test]
fn a_named_key_file_is_refused_and_left_in_place() {
    let mut layout = Layout::new(SSO_CONFIG);
    let key_file = layout.settings.config_file.with_file_name("credentials");
    std::fs::write(&key_file, FAKE_KEY_FILE).expect("a fake key file");
    layout.settings.credentials_file = key_file.clone();

    let reason = isolation_refused(layout.check_with(&layout.env(&layout.home)));

    assert!(reason.contains("aws_access_key_id"), "{reason}");
    assert!(
        !reason.contains("AKIDFAKE") && !reason.contains("fake-secret"),
        "{reason}"
    );
    let left = std::fs::read_to_string(&key_file).expect("the file is still there");
    assert_eq!(left, FAKE_KEY_FILE, "never changed or removed");
}

#[test]
fn an_old_key_file_beside_the_config_is_never_used() {
    let layout = Layout::new(SSO_CONFIG);
    let old = layout.settings.config_file.with_file_name("credentials");
    std::fs::write(&old, FAKE_KEY_FILE).expect("a fake key file");

    let isolated = layout
        .check_with(&layout.env(&layout.home))
        .expect("isolated");

    assert_eq!(isolated.chain, vec!["assistants".to_owned()]);
    let pinned = pinned_env(&layout.settings);
    assert!(
        pinned.iter().all(|(_, path)| *path != old),
        "the SDK is pointed away"
    );
    assert_eq!(
        std::fs::read_to_string(&old).expect("still there"),
        FAKE_KEY_FILE
    );
}

/// #14805: a link at `.aws`, `.aws/sso/cache` or the cache file is refused
/// at the isolation check, and a flow approved through one writes no token.
#[tokio::test]
async fn a_linked_cache_path_is_refused_and_no_token_is_written() {
    let layout = Layout::new(SSO_CONFIG);
    let owner_cache = private_dir(&cache_dir_in(&layout.owner));
    let link = |target: &Path, at: &Path| std::os::unix::fs::symlink(target, at).expect("link");
    let aws = layout.home.join(".aws");

    link(&layout.owner.join(".aws"), &aws);
    isolation_refused(layout.check_with(&layout.env(&layout.home)));
    std::fs::remove_file(&aws).expect("unlink");

    let sso = private_dir(&aws.join("sso"));
    link(&owner_cache, &sso.join("cache"));
    isolation_refused(layout.check_with(&layout.env(&layout.home)));
    std::fs::remove_file(sso.join("cache")).expect("unlink");

    let cache = private_dir(&sso.join("cache"));
    let isolated = layout
        .check_with(&layout.env(&layout.home))
        .expect("real directories pass");
    let owner_file = owner_cache.join("owner.json");
    std::fs::write(&owner_file, "{}").expect("owner file");
    link(&owner_file, &isolated.cache_file);
    isolation_refused(layout.check_with(&layout.env(&layout.home)));
    assert!(isolated.cache_file.starts_with(&cache));

    // `.aws` turns into a link to another cache while a flow shows its code:
    // the approved token is refused at the write and lands nowhere.
    let fx = Fixture::new(SelfStart::StartDeviceCode);
    fx.oidc.script_polls(vec![
        Err(OidcError::AuthorizationPending),
        Ok(grant("new-access", None)),
    ]);
    let keeper = fx.keeper();
    assert!(matches!(
        keeper.ensure_fresh().await,
        Ok(Freshness::SignInNeeded { .. })
    ));
    let flow = keeper.take_flow().expect("a flow");
    for _ in 0..100 {
        if fx.board().flow.and_then(|f| f.user_code).is_some() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(
        fx.board().flow.is_some_and(|f| f.user_code.is_some()),
        "code shown"
    );
    let fx_aws = fx
        .cache_file
        .ancestors()
        .nth(3)
        .expect(".aws")
        .to_path_buf();
    std::fs::remove_dir_all(&fx_aws).expect("drop the real .aws");
    let other = tempfile::tempdir().expect("tempdir");
    let other_cache = private_dir(&cache_dir_in(other.path()));
    link(&other.path().join(".aws"), &fx_aws);

    let outcome = flow.await.expect("task");
    assert!(
        matches!(outcome, Err(SignInError::Isolation(_))),
        "{outcome:?}"
    );
    assert_eq!(
        std::fs::read_dir(&other_cache).expect("list").count(),
        0,
        "no token reached the linked cache"
    );
    assert!(fx.board().lapsed, "still sign-in needed");
}
