//! Every limit, identity, engine and endpoint the crate uses, in one place.
//!
//! Why: #12413 requires the engine and User-Agent lists to be data in one
//! place, so a reviewer can see everything the crate presents to third-party
//! sites without reading the request code.
//! What: constants only; no logic. Values follow upstream sharp-search 1.1.1
//! (`fetch.py`, `server.py`) unless a comment says otherwise.

use std::time::Duration;

use primp::{Impersonate, ImpersonateOS};

// --- Identities -------------------------------------------------------------

/// The browser primp impersonates for page fetches and engine requests.
pub const SAFARI: Impersonate = Impersonate::SafariV26_4;
/// The operating system paired with [`SAFARI`].
pub const SAFARI_OS: ImpersonateOS = ImpersonateOS::MacOS;

/// The link previews of Slack and iMessage, tried in order after a refusal,
/// through a client with no impersonation.
pub const FALLBACK_AGENTS: [&str; 2] = [
    "Slackbot-LinkExpanding 1.0 (+https://api.slack.com/robots)",
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_11_1) AppleWebKit/601.2.4 (KHTML, like Gecko) Version/9.0.1 Safari/601.2.4 facebookexternalhit/1.1 Facebot Twitterbot/1.0",
];

/// The browser tried last, after [`FALLBACK_AGENTS`]. Not upstream: primp's
/// Safari hello has no GREASE and a Chrome-style certificate-compression list,
/// so some Cloudflare sites refuse it while they serve curl_cffi's Safari and
/// primp's Chrome. See #12413.
pub const CHROME: Impersonate = Impersonate::ChromeV153;
/// The operating system paired with [`CHROME`].
pub const CHROME_OS: ImpersonateOS = ImpersonateOS::MacOS;

// --- Fetch limits -----------------------------------------------------------

/// Body bytes read before the read stops (upstream `2 << 20`).
pub const MAX_BYTES: usize = 2 << 20;
/// Redirect hops followed by hand, each re-checked by the address guard.
pub const MAX_REDIRECTS: usize = 5;
/// Deadline for a whole fetch, fallbacks included.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
/// Connect and stall limit for one request.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// A scripted page with less text than this may be a bot check.
pub const SPARSE: usize = 1000;
/// A scripted page with fewer links than this may be a bot check.
pub const SPARSE_LINKS: usize = 10;
/// Characters per page returned by `fetch`.
pub const PAGE_CHARACTERS: usize = 40_000;
/// Statuses a bot check answers with; 202 and 405 are AWS WAF's challenge
/// and CAPTCHA.
pub const REFUSALS: [u16; 5] = [202, 401, 403, 405, 429];
/// Body markers of Anubis and Akamai, which answer 200 with a bot check.
pub const BOT_CHECKS: [&[u8]; 2] = [b"id=\"anubis_version\"", b"id=\"sec-if-cpt-container\""];

// --- Search -----------------------------------------------------------------

/// Results returned when the caller gives no limit.
pub const DEFAULT_LIMIT: usize = 8;
/// Most results one search returns.
pub const MAX_LIMIT: usize = 20;
/// Snippet characters kept; a longer snippet ends in "…".
pub const MAX_SNIPPET: usize = 500;
/// Time each engine gets; a slower engine is reported as failed.
pub const ENGINE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long an engine that refused us (403/429/CAPTCHA) is skipped. Not
/// upstream: keeps a blocked engine from costing every search its timeout.
pub const ENGINE_SUSPENSION: Duration = Duration::from_secs(600);
/// How long an engine that timed out is skipped. Not upstream: from this
/// network Google answers the CSE leg only after its timeout.
pub const TIMEOUT_SUSPENSION: Duration = Duration::from_secs(60);

/// One search back end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Engine {
    /// Name used in results and errors.
    pub name: &'static str,
    /// Score multiplier in the merge.
    pub weight: f64,
}

/// DuckDuckGo's HTML results page (scraped).
pub const DUCKDUCKGO: Engine = Engine {
    name: "duckduckgo",
    weight: 1.0,
};
/// Yahoo web search results page (scraped).
pub const YAHOO: Engine = Engine {
    name: "yahoo",
    weight: 1.0,
};
/// Google Programmable Search element endpoint, no API key.
pub const GOOGLE_CSE: Engine = Engine {
    name: "google cse",
    weight: 1.0,
};
/// The engines every search fans out to.
pub const ENGINES: [Engine; 3] = [DUCKDUCKGO, YAHOO, GOOGLE_CSE];
/// Brave Search API, keyed: asked only when the caller passes a key.
pub const BRAVE: Engine = Engine {
    name: "brave",
    weight: 1.0,
};
/// Engines whose results sort ahead of every other result in the merge.
pub const RANKED_FIRST: [&str; 1] = [BRAVE.name];

/// Brave Search web endpoint; the query goes in `q`, the key in the
/// `X-Subscription-Token` header.
pub const BRAVE_URL: &str = "https://api.search.brave.com/res/v1/web/search";
/// Characters kept of a keyed engine's failure reason; a longer one ends
/// in "…".
pub const MAX_REASON: usize = 200;

/// DuckDuckGo HTML endpoint; the query goes in `q`.
pub const DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com/html/";
/// Yahoo search endpoint; the query goes in `p`.
pub const YAHOO_URL: &str = "https://search.yahoo.com/search";
/// Loader script that carries a short-lived CSE token.
pub const CSE_LOADER_URL: &str = "https://cse.google.com/cse/cse.js";
/// CSE element results endpoint (JSONP).
pub const CSE_ELEMENT_URL: &str = "https://cse.google.com/cse/element/v1";
/// Public partner ID of the blackle.com search box, borrowed. Not a secret,
/// but a third party's identifier that Google can revoke at any time.
pub const CSE_CX: &str = "partner-pub-8993703457585266:4862972284";
/// How long a CSE token is reused.
pub const CSE_TOKEN_TTL: Duration = Duration::from_secs(3600);
/// Results asked of the CSE endpoint.
pub const CSE_PAGE_SIZE: usize = 20;
