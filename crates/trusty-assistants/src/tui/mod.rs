//! `ta tui`: the Trusty Assistants chat in a terminal (#12453 I6).
//!
//! Why: the owner wants the chat the web page shows, in a terminal, without a
//! second server or a second description of a thread. `ta tui` is only an
//! HTTP client of the chat server (ADR-0032: `ta` opens no listener) and
//! renders the same JSON the page renders.
//! What: [`run`] parses `[--url <server>]`, then hands a [`client::Client`]
//! and an [`app::App`] to the terminal layer (`term`). The layers:
//!
//! - `model`: the server's JSON;
//! - `view` and `wrap`: pure data to lines (no terminal), the part the
//!   contract test drives;
//! - `app`: screens, keys and stream handling (no terminal, no network);
//! - `client` and `sse`: the routes and the turn stream;
//! - `owner_token`: the owner token every write carries (#13159);
//! - `term`: drawing (OSC-8 links) and the system viewer.
//!
//! Test: `tests/tui_contract.rs` (the view model on the captured server
//! JSON), `app::tests`, `view::tests`, `client::tests`, `sse::tests`,
//! `wrap::tests`, `tui::tests::url_flag_parses`.

pub mod app;
pub mod client;
pub mod model;
pub mod owner_token;
pub mod sse;
mod term;
pub mod view;
pub mod wrap;

/// A `ta tui` failure.
#[derive(Debug, thiserror::Error)]
pub enum TuiError {
    #[error("bad server url {0}: {1}")]
    BadUrl(String, String),
    #[error("usage: {0}")]
    Usage(String),
    #[error("request {0} failed: {1}")]
    Http(String, String),
    #[error("{path} answered {status}: {message}")]
    Status {
        path: String,
        status: u16,
        message: String,
    },
    #[error("stream {0} stopped: {1}")]
    Stream(String, String), // See #12453
    #[error("owner token unavailable: {0}")]
    OwnerToken(String), // See #13159
    #[error("{0} answered JSON ta tui cannot read: {1}")]
    Decode(String, String),
    #[error("terminal: {0}")]
    Terminal(#[from] std::io::Error),
}

/// The server URL `args` (the words after `tui`) name; the default without `--url`.
///
/// Test: `tui::tests::url_flag_parses`.
pub fn parse_url(args: &[String]) -> Result<String, TuiError> {
    match args {
        [] => Ok(client::DEFAULT_URL.to_string()),
        [flag, url] if flag == "--url" => Ok(url.clone()),
        [one] if one.starts_with("--url=") => Ok(one["--url=".len()..].to_string()),
        _ => Err(TuiError::Usage(
            "ta tui [--url http://127.0.0.1:47617]".into(),
        )),
    }
}

/// `ta tui [--url <server>]`: the full-screen chat until `q` or Ctrl-C.
///
/// Why: the terminal entry point of the chat (#12453 I6).
/// What: checks the URL, then runs the terminal loop; the terminal is
/// restored on every exit path.
/// Test: `tui::tests::url_flag_parses`; the loop itself needs a terminal and
/// is driven through `app::tests`.
pub async fn run(args: &[String]) -> Result<(), TuiError> {
    let url = parse_url(args)?;
    let client = client::Client::new(&url)?;
    term::run(client, app::App::default()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_flag_parses() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_url(&[]).expect("default"), client::DEFAULT_URL);
        assert_eq!(
            parse_url(&s(&["--url", "http://127.0.0.1:9"])).expect("flag"),
            "http://127.0.0.1:9"
        );
        assert_eq!(
            parse_url(&s(&["--url=http://127.0.0.1:9"])).expect("flag="),
            "http://127.0.0.1:9"
        );
        assert!(parse_url(&s(&["--port", "1"])).is_err());
    }
}
