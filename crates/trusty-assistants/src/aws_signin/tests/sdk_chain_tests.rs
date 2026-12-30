//! Key mode through the SDK itself: the isolated files, the real
//! `ProfileFileCredentialsProvider`, and a fake STS (Db3).
//!
//! Why: the ta checks prove the files have the one allowed shape; this proves
//! the SDK, given exactly those files, signs inference as the assumed role:
//! the source key signs one STS `AssumeRole` for the runtime profile's role,
//! and the credentials handed to Bedrock are that role's, with no SSO, OIDC
//! or interactive step. The key file is a FAKE under a temp home; the HTTP
//! client answers every request locally, so nothing reaches the network.
//! Test: this module.

use std::sync::{Arc, Mutex};

use aws_config::Region;
use aws_config::profile::ProfileFileCredentialsProvider;
use aws_config::provider_config::ProviderConfig;
use aws_credential_types::provider::ProvideCredentials as _;
use aws_runtime::env_config::file::{EnvConfigFileKind, EnvConfigFiles};
use aws_smithy_runtime_api::client::http::{
    HttpClient, HttpConnector, HttpConnectorFuture, HttpConnectorSettings, SharedHttpConnector,
};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use aws_smithy_runtime_api::client::runtime_components::RuntimeComponents;
use aws_smithy_runtime_api::http::StatusCode;
use aws_smithy_types::body::SdkBody;

use super::private_dir;

const SOURCE_KEY_ID: &str = "AKIDFAKESOURCE00000";
const ROLE: &str = "assistants-readonly";
const ASSUMED_KEY_ID: &str = "ASIAFAKEASSUMED0000";

const CONFIG: &str = "\
[profile assistants-user]
region = us-east-1

[profile assistants]
role_arn = arn:aws:iam::000000000000:role/assistants-readonly
source_profile = assistants-user
role_session_name = assistants
region = us-east-1
";

const ASSUME_ROLE_XML: &str = r#"<AssumeRoleResponse xmlns="https://sts.amazonaws.com/doc/2011-06-15/">
<AssumeRoleResult>
<AssumedRoleUser><AssumedRoleId>AROAFAKE:assistants</AssumedRoleId><Arn>arn:aws:sts::000000000000:assumed-role/assistants-readonly/assistants</Arn></AssumedRoleUser>
<Credentials><AccessKeyId>ASIAFAKEASSUMED0000</AccessKeyId><SecretAccessKey>fake-assumed-secret</SecretAccessKey><SessionToken>fake-session-token</SessionToken><Expiration>2099-01-01T00:00:00Z</Expiration></Credentials>
</AssumeRoleResult>
<ResponseMetadata><RequestId>00000000-0000-0000-0000-000000000000</RequestId></ResponseMetadata>
</AssumeRoleResponse>"#;

/// One request the fake saw: host, the signing key id, and the form body.
#[derive(Debug, Clone)]
struct Seen {
    uri: String,
    authorization: String,
    body: String,
}

/// A fake STS: records each request and answers `AssumeRole`; anything else
/// is a 400, so an unexpected call fails the test instead of the network.
#[derive(Debug, Clone, Default)]
struct FakeSts {
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl HttpConnector for FakeSts {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let body = request
            .body()
            .bytes()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        let seen = Seen {
            uri: request.uri().to_owned(),
            authorization: request
                .headers()
                .get("authorization")
                .unwrap_or("")
                .to_owned(),
            body,
        };
        let assume = seen.body.contains("Action=AssumeRole");
        self.seen.lock().expect("lock").push(seen);
        let (status, text) = if assume {
            (200, ASSUME_ROLE_XML)
        } else {
            (400, "unexpected")
        };
        let status = StatusCode::try_from(status).expect("status");
        let mut response = HttpResponse::new(status, SdkBody::from(text));
        response.headers_mut().insert("content-type", "text/xml");
        HttpConnectorFuture::ready(Ok(response))
    }
}

impl HttpClient for FakeSts {
    fn http_connector(
        &self,
        _settings: &HttpConnectorSettings,
        _components: &RuntimeComponents,
    ) -> SharedHttpConnector {
        SharedHttpConnector::new(self.clone())
    }
}

#[tokio::test]
async fn the_sdk_signs_inference_as_the_assumed_role() {
    let root = tempfile::tempdir().expect("tempdir");
    let aws = private_dir(&root.path().join("aws-assistants"));
    std::fs::write(aws.join("config"), CONFIG).expect("config");
    std::fs::write(
        aws.join("credentials"),
        format!(
            "[assistants-user]\naws_access_key_id = {SOURCE_KEY_ID}\n\
             aws_secret_access_key = fake-source-secret\n"
        ),
    )
    .expect("fake key file");
    let files = EnvConfigFiles::builder()
        .with_file(EnvConfigFileKind::Config, aws.join("config"))
        .with_file(EnvConfigFileKind::Credentials, aws.join("credentials"))
        .build();
    let sts = FakeSts::default();
    let provider_config = ProviderConfig::without_region()
        .with_region(Some(Region::new("us-east-1")))
        .with_http_client(sts.clone());
    let provider = ProfileFileCredentialsProvider::builder()
        .configure(&provider_config)
        .profile_files(files)
        .profile_name("assistants")
        .build();

    let credentials = provider.provide_credentials().await.expect("credentials");

    assert_eq!(
        credentials.access_key_id(),
        ASSUMED_KEY_ID,
        "the assumed role's key"
    );
    assert_eq!(
        credentials.account_id().map(|a| a.as_str()),
        Some("000000000000"),
        "from the assumed-role Arn"
    );
    let seen = sts.seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1, "one STS call, no SSO or OIDC call: {seen:?}");
    let call = &seen[0];
    assert!(call.uri.contains("sts."), "{}", call.uri);
    assert!(call.body.contains("Action=AssumeRole"), "{}", call.body);
    assert!(
        call.body.contains(ROLE),
        "the runtime profile's role: {}",
        call.body
    );
    assert!(
        call.authorization
            .contains(&format!("Credential={SOURCE_KEY_ID}/")),
        "signed with the isolated source key"
    );
}
