//! Typed errors for `fetch` and `search`. Fetch messages follow upstream's
//! wording so reports read like upstream's `tests/bots.py` output.

use crate::config::REFUSALS;

/// Why a page could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    /// The address is not an absolute http or https URL.
    #[error("not an http(s) URL: {0}")]
    NotHttp(String),
    /// The host name did not resolve.
    #[error("could not resolve {0}")]
    Resolve(String),
    /// The host, or one of its addresses, is not public (#12413 guard).
    #[error("{0} is not a public address")]
    NotPublic(String),
    /// The HTTP client could not be built.
    #[error("could not build the HTTP client: {0}")]
    Client(String),
    /// Connect, TLS or transfer failure.
    #[error("could not load the page: {0}")]
    Load(String),
    /// More than the allowed number of redirects.
    #[error("could not load the page: too many redirects")]
    TooManyRedirects,
    /// The final response had status 400 or higher.
    #[error("could not load the page: HTTP {0}")]
    Status(u16),
    /// Every identity met a bot-check page.
    #[error("could not load the page: blocked by a bot check")]
    BotCheck,
    /// The whole fetch ran past its deadline.
    #[error("could not load the page: timed out")]
    Timeout,
    /// The content type is not text, JSON, XML or JavaScript.
    #[error("not a text page: {0}")]
    NotText(String),
}

impl FetchError {
    /// Whether another identity may get through (upstream `Blocked`).
    ///
    /// Test: `refusal_statuses_are_blocked`.
    pub fn is_refusal(&self) -> bool {
        match self {
            FetchError::Status(code) => REFUSALS.contains(code),
            FetchError::BotCheck => true,
            _ => false,
        }
    }
}

/// One engine that gave no results, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineFailure {
    /// Engine name from `config::ENGINES`.
    pub engine: &'static str,
    /// What went wrong, for example `HTTP 403` or `timed out`.
    pub reason: String,
}

impl std::fmt::Display for EngineFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.engine, self.reason)
    }
}

/// Why a search returned nothing. A search with any result is `Ok`, even
/// when some engines failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SearchError {
    /// The query was empty or only whitespace.
    #[error("The query is empty")]
    EmptyQuery,
    /// Every engine failed.
    #[error("No results found. Engines that failed: {}", join(.0))]
    AllFailed(Vec<EngineFailure>),
    /// At least one engine answered, with no results; `failed` lists the rest.
    #[error("No results found{}", failed_suffix(.failed))]
    NoResults {
        /// Engines that failed rather than answering empty.
        failed: Vec<EngineFailure>,
    },
}

fn join(failures: &[EngineFailure]) -> String {
    failures
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

fn failed_suffix(failures: &[EngineFailure]) -> String {
    if failures.is_empty() {
        String::new()
    } else {
        format!(". Engines that failed: {}", join(failures))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_statuses_are_blocked() {
        assert!(FetchError::Status(403).is_refusal());
        assert!(FetchError::Status(202).is_refusal());
        assert!(FetchError::BotCheck.is_refusal());
        assert!(!FetchError::Status(500).is_refusal());
        assert!(!FetchError::Timeout.is_refusal());
    }

    #[test]
    fn search_errors_name_failed_engines() {
        let failed = vec![EngineFailure {
            engine: "yahoo",
            reason: "HTTP 403".into(),
        }];
        assert_eq!(
            SearchError::AllFailed(failed.clone()).to_string(),
            "No results found. Engines that failed: yahoo: HTTP 403"
        );
        assert_eq!(
            SearchError::NoResults { failed: vec![] }.to_string(),
            "No results found"
        );
    }
}
