//! The owner token `ta tui` sends on every write to the chat server (#13159).
//!
//! Why: ta-chat refuses a POST that has no `Origin` unless it carries one
//! `X-TA-Owner-Token` equal to the owner token file
//! (`prototype/chat/owner_route.py` `has_owner_token`). `ta tui` sends no
//! `Origin`, so without the header every write answers 403 `owner_required`.
//! What: [`token_file`] resolves the file the way ta-chat resolves its default:
//! a non-empty `$TA_OWNER_TOKEN_FILE`, else
//! `~/Library/Application Support/Trusty Mobile Gateway/owner-token`. ta-chat's
//! own `--owner-token-file` flag outranks both; `ta tui` cannot see it, so a
//! server started with that flag needs the same path in `TA_OWNER_TOKEN_FILE`.
//! [`header`] reads the file on each write through
//! `trusty_common::console_token::load_from_path`, the reader trusty-console
//! uses for the same file: a regular file, no group or other permission bit,
//! 32 to 4096 visible ASCII bytes. Any failure is [`TuiError::OwnerToken`],
//! which names the path and the problem, never the value.
//! Test: `owner_token::tests::the_env_value_wins_then_the_home_default`,
//! `client::tests::a_write_carries_the_owner_token_from_the_file`,
//! `client::tests::a_write_without_a_usable_owner_token_sends_nothing`.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use reqwest::header::HeaderValue;

use super::TuiError;

/// The header ta-chat reads (`owner_route.OWNER_TOKEN_HEADER`), lower-cased.
pub const OWNER_TOKEN_HEADER: &str = "x-ta-owner-token";
/// The variable that names the token file (`owner_route.TOKEN_FILE_ENV`).
pub const TOKEN_FILE_ENV: &str = "TA_OWNER_TOKEN_FILE";
/// ta-chat's default token file, relative to the home directory.
const DEFAULT_TOKEN_FILE: &str = "Library/Application Support/Trusty Mobile Gateway/owner-token";

/// The token file `env` (the value of [`TOKEN_FILE_ENV`]) names, else the default under `home`.
///
/// Why: `ta tui` must read the file ta-chat reads by default (#13159).
/// What: a non-empty `env` is the path; an unset or empty one falls back to
/// [`DEFAULT_TOKEN_FILE`] under `home`, as ta-chat's `os.environ.get(...) or
/// DEFAULT_TOKEN_FILE` does. `None` when neither names a path.
/// Test: `owner_token::tests::the_env_value_wins_then_the_home_default`.
pub fn token_file(env: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    match env {
        Some(value) if !value.is_empty() => Some(PathBuf::from(value)),
        _ => home.map(|h| h.join(DEFAULT_TOKEN_FILE)),
    }
}

/// [`token_file`] over this process's environment and home directory.
pub fn token_file_from_env() -> Option<PathBuf> {
    token_file(std::env::var_os(TOKEN_FILE_ENV), dirs::home_dir())
}

/// The [`OWNER_TOKEN_HEADER`] value read from `path`, marked sensitive.
///
/// Why: a write must carry the token, or fail before it is sent; an empty or
/// guessed header would only earn a 403 (#13159).
/// What: reads `path` on every call, so a rotated token needs no restart. A
/// missing path, a missing or unreadable file, any group or other permission
/// bit, or a malformed token is [`TuiError::OwnerToken`]. The value is marked
/// sensitive, so a `Debug` of the request's headers prints no token.
/// Test: `client::tests::a_write_carries_the_owner_token_from_the_file`,
/// `client::tests::a_write_without_a_usable_owner_token_sends_nothing`.
pub fn header(path: Option<&Path>) -> Result<HeaderValue, TuiError> {
    let path = path.ok_or_else(|| {
        TuiError::OwnerToken(format!("no home directory and {TOKEN_FILE_ENV} is unset"))
    })?;
    // The error names the path and the problem, never the file content.
    let token = trusty_common::console_token::load_from_path(path)
        .map_err(|e| TuiError::OwnerToken(e.to_string()))?;
    let mut value = HeaderValue::from_str(token.expose())
        .map_err(|_| TuiError::OwnerToken(format!("{}: not a header value", path.display())))?;
    value.set_sensitive(true);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_env_value_wins_then_the_home_default() {
        let home = PathBuf::from("/home/someone");
        let default = home.join(DEFAULT_TOKEN_FILE);
        assert_eq!(
            token_file(Some("/run/tok".into()), Some(home.clone())),
            Some(PathBuf::from("/run/tok"))
        );
        // an empty variable is unset, as ta-chat treats it
        assert_eq!(
            token_file(Some(OsString::new()), Some(home.clone())),
            Some(default.clone())
        );
        assert_eq!(token_file(None, Some(home)), Some(default));
        assert_eq!(token_file(None, None), None);
    }
}
