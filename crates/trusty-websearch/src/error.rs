//! Typed fetch errors. The messages follow upstream's wording so a spike
//! report reads the same as upstream's `tests/bots.py` output.

/// Why a page could not be read.
#[derive(Debug, thiserror::Error)]
pub enum FetchError {
    /// The address is not an absolute http or https URL.
    #[error("not an http(s) URL: {0}")]
    NotHttp(String),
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
    /// The whole fetch ran past its deadline.
    #[error("could not load the page: timed out")]
    Timeout,
    /// The content type is not text, JSON, XML or JavaScript.
    #[error("not a text page: {0}")]
    NotText(String),
}

/// Statuses that a bot check answers with: 202 and 405 are AWS WAF's
/// challenge and CAPTCHA (upstream `REFUSALS`).
pub const REFUSALS: [u16; 5] = [202, 401, 403, 405, 429];

impl FetchError {
    /// Whether another identity may get through (upstream `Blocked`).
    ///
    /// Test: `refusal_statuses_are_blocked`.
    pub fn is_refusal(&self) -> bool {
        matches!(self, FetchError::Status(code) if REFUSALS.contains(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_statuses_are_blocked() {
        assert!(FetchError::Status(403).is_refusal());
        assert!(FetchError::Status(202).is_refusal());
        assert!(!FetchError::Status(500).is_refusal());
        assert!(!FetchError::Timeout.is_refusal());
    }
}
