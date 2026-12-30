//! The SSO-OIDC user sign-in calls, behind a seam (Db3).
//!
//! Why: the device-code sign-in and the token refresh are the only AWS calls
//! ta makes for the sign-in. They are the OAuth calls `aws sso login` makes:
//! unauthenticated, no IAM or SSO-admin API, no grant of any permission. A
//! trait seam lets every sign-in path be tested with no network.
//! What: [`SsoOidc`] has four calls: `register_client`,
//! `start_device_authorization`, `create_token_device` (one poll) and
//! `refresh`. [`HttpSsoOidc`] sends them as the REST-JSON requests of the
//! `oidc.<region>.amazonaws.com` endpoint. [`classify`] maps an error answer
//! to an [`OidcError`] by its OAuth `error` field or its `x-amzn-ErrorType`
//! header; no error carries a response body. `Debug` prints no secret.
//! Test: `super::tests::oidc_tests`.

use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone as _, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;

/// The grant type of a device-code token poll.
pub const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

/// A registered OIDC client.
#[derive(Clone, PartialEq, Eq)]
pub struct Registration {
    /// The client id.
    pub client_id: String,
    /// The client secret.
    pub client_secret: String,
    /// When the registration expires.
    pub expires_at: DateTime<Utc>,
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registration")
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

/// A started device authorization.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceStart {
    /// The device code ta polls with. Never shown or logged.
    pub device_code: String,
    /// The code the owner checks on the verification page.
    pub user_code: String,
    /// The verification page.
    pub verification_uri: String,
    /// The page with the user code filled in, when AWS sent one.
    pub verification_uri_complete: Option<String>,
    /// Seconds until the device code expires.
    pub expires_in: i64,
    /// Seconds between polls.
    pub interval: i64,
}

impl fmt::Debug for DeviceStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceStart")
            .field("expires_in", &self.expires_in)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

/// A granted access token.
#[derive(Clone, PartialEq, Eq)]
pub struct TokenGrant {
    /// The access token.
    pub access_token: String,
    /// Seconds until it expires.
    pub expires_in: i64,
    /// A refresh token, when one was granted.
    pub refresh_token: Option<String>,
}

impl fmt::Debug for TokenGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenGrant")
            .field("expires_in", &self.expires_in)
            .finish_non_exhaustive()
    }
}

/// Why an SSO-OIDC call gave no result.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OidcError {
    /// The owner has not answered the device code yet.
    #[error("the sign-in is waiting for approval")]
    AuthorizationPending,
    /// Polling too often; wait longer.
    #[error("SSO-OIDC asked to poll more slowly")]
    SlowDown,
    /// The owner refused the device code.
    #[error("the sign-in was refused")]
    AccessDenied,
    /// The device code, or the refresh token, has expired.
    #[error("the device code or the sign-in session has expired")]
    ExpiredToken,
    /// The grant is no longer valid (the session ended or was revoked).
    #[error("the sign-in session is no longer valid")]
    InvalidGrant,
    /// Any other refusal, by its error code.
    #[error("SSO-OIDC refused the request ({0})")]
    Refused(String),
    /// The request did not reach SSO-OIDC or got no answer.
    #[error("SSO-OIDC could not be reached: {0}")]
    Transport(String),
    /// The answer was not the expected JSON.
    #[error("SSO-OIDC answered with an unreadable body")]
    Malformed,
}

impl OidcError {
    /// Whether the error says the sign-in itself is over, so a person must
    /// sign in again: only a definite `invalid_grant` or `expired_token`.
    /// Any other answer, a server error included, keeps the current token.
    /// Test: `super::tests::keeper_tests::a_server_error_on_refresh_keeps_the_token`.
    pub fn ends_session(&self) -> bool {
        matches!(self, Self::ExpiredToken | Self::InvalidGrant)
    }
}

/// The SSO-OIDC calls of a sign-in.
#[async_trait]
pub trait SsoOidc: Send + Sync {
    /// Register a public client for the device-code and refresh grants.
    async fn register_client(
        &self,
        region: &str,
        scopes: &[String],
    ) -> Result<Registration, OidcError>;

    /// Start a device authorization for `start_url`.
    async fn start_device_authorization(
        &self,
        region: &str,
        registration: &Registration,
        start_url: &str,
    ) -> Result<DeviceStart, OidcError>;

    /// Poll once for the token of `device_code`.
    async fn create_token_device(
        &self,
        region: &str,
        registration: &Registration,
        device_code: &str,
    ) -> Result<TokenGrant, OidcError>;

    /// Exchange `refresh_token` for a new access token.
    async fn refresh(
        &self,
        region: &str,
        registration: &Registration,
        refresh_token: &str,
    ) -> Result<TokenGrant, OidcError>;
}

/// The real SSO-OIDC endpoint over HTTPS.
pub struct HttpSsoOidc {
    client: reqwest::Client,
}

impl HttpSsoOidc {
    /// A client with a 30 s request timeout.
    pub fn new() -> Result<Self, OidcError> {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| OidcError::Transport(e.to_string()))?;
        Ok(Self { client })
    }

    async fn post(&self, region: &str, path: &str, body: Value) -> Result<Value, OidcError> {
        let url = format!("{}{path}", endpoint_for(region));
        let response = self
            .client
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|e| OidcError::Transport(e.without_url().to_string()))?;
        let status = response.status().as_u16();
        let error_type = response
            .headers()
            .get("x-amzn-errortype")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let value: Value = response.json().await.unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(value);
        }
        Err(classify(status, error_type.as_deref(), &value))
    }
}

/// The SSO-OIDC base URL for `region`.
/// Test: `super::tests::oidc_tests::the_endpoint_is_the_regional_oidc_host`.
pub fn endpoint_for(region: &str) -> String {
    format!("https://oidc.{region}.amazonaws.com")
}

/// The [`OidcError`] of an error answer.
///
/// What: a 5xx or a 429 is [`OidcError::Transport`] (retryable) whatever
/// its code. Otherwise the OAuth `error` field wins, then the
/// `x-amzn-ErrorType` header (its part before `:`).
/// Test: `super::tests::oidc_tests::error_answers_map_to_their_class`,
/// `super::tests::oidc_tests::a_server_error_is_transport_whatever_its_code`.
pub fn classify(status: u16, error_type: Option<&str>, body: &Value) -> OidcError {
    let field = body.get("error").and_then(Value::as_str);
    let header = error_type.map(|t| t.split(':').next().unwrap_or(t));
    let code = field.or(header).unwrap_or_default();
    if status >= 500 || status == 429 {
        let code: String = code.chars().take(64).collect();
        return OidcError::Transport(format!("HTTP {status} {code}").trim_end().to_owned());
    }
    match code {
        "authorization_pending" | "AuthorizationPendingException" => {
            OidcError::AuthorizationPending
        }
        "slow_down" | "SlowDownException" => OidcError::SlowDown,
        "access_denied" | "AccessDeniedException" => OidcError::AccessDenied,
        "expired_token" | "ExpiredTokenException" => OidcError::ExpiredToken,
        "invalid_grant" | "InvalidGrantException" => OidcError::InvalidGrant,
        "" => OidcError::Refused(format!("HTTP {status}")),
        other => OidcError::Refused(other.chars().take(64).collect()),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterAnswer {
    client_id: String,
    client_secret: String,
    client_secret_expires_at: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeviceAnswer {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: i64,
    #[serde(default)]
    interval: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenAnswer {
    access_token: String,
    expires_in: i64,
    refresh_token: Option<String>,
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, OidcError> {
    serde_json::from_value(value).map_err(|_| OidcError::Malformed)
}

fn grant(answer: TokenAnswer) -> TokenGrant {
    TokenGrant {
        access_token: answer.access_token,
        expires_in: answer.expires_in,
        refresh_token: answer.refresh_token,
    }
}

#[async_trait]
impl SsoOidc for HttpSsoOidc {
    async fn register_client(
        &self,
        region: &str,
        scopes: &[String],
    ) -> Result<Registration, OidcError> {
        let body = json!({
            "clientName": "trusty-assistants",
            "clientType": "public",
            "scopes": scopes,
            "grantTypes": [DEVICE_GRANT, "refresh_token"],
        });
        let answer: RegisterAnswer = decode(self.post(region, "/client/register", body).await?)?;
        let expires_at = Utc
            .timestamp_opt(answer.client_secret_expires_at, 0)
            .single()
            .ok_or(OidcError::Malformed)?;
        Ok(Registration {
            client_id: answer.client_id,
            client_secret: answer.client_secret,
            expires_at,
        })
    }

    async fn start_device_authorization(
        &self,
        region: &str,
        registration: &Registration,
        start_url: &str,
    ) -> Result<DeviceStart, OidcError> {
        let body = json!({
            "clientId": registration.client_id,
            "clientSecret": registration.client_secret,
            "startUrl": start_url,
        });
        let answer: DeviceAnswer = decode(self.post(region, "/device_authorization", body).await?)?;
        Ok(DeviceStart {
            device_code: answer.device_code,
            user_code: answer.user_code,
            verification_uri: answer.verification_uri,
            verification_uri_complete: answer.verification_uri_complete,
            expires_in: answer.expires_in,
            interval: answer.interval.unwrap_or(5),
        })
    }

    async fn create_token_device(
        &self,
        region: &str,
        registration: &Registration,
        device_code: &str,
    ) -> Result<TokenGrant, OidcError> {
        let body = json!({
            "clientId": registration.client_id,
            "clientSecret": registration.client_secret,
            "grantType": DEVICE_GRANT,
            "deviceCode": device_code,
        });
        decode(self.post(region, "/token", body).await?).map(grant)
    }

    async fn refresh(
        &self,
        region: &str,
        registration: &Registration,
        refresh_token: &str,
    ) -> Result<TokenGrant, OidcError> {
        let body = json!({
            "clientId": registration.client_id,
            "clientSecret": registration.client_secret,
            "grantType": "refresh_token",
            "refreshToken": refresh_token,
        });
        decode(self.post(region, "/token", body).await?).map(grant)
    }
}
