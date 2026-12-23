//! Web search and page fetch, a port of Belluxx/sharp-search 1.1.1 (commit
//! ba28252, MIT; notice in `LICENSE-sharp-search`).
//!
//! Why: the research agent needs fresh search results and a page reader that
//! gets past common bot protection, as a library with no daemon or socket.
//! What: [`search()`] fans out to DuckDuckGo HTML, Yahoo and Google CSE and
//! merges the results; [`search_with_brave`] adds the keyed Brave Search API
//! when the caller passes a [`Brave`] built from its key; [`fetch()`] reads a page as text in 40,000-character
//! parts through a Safari-profile primp client, falling back to link-preview
//! user agents and then a Chrome profile, and refuses non-public addresses.
//! Every engine, identity and
//! limit is in [`config`].
//! Test: unit tests per module; network: `tests/bots_spike.rs`
//! (`fallback_bot_set`) and `tests/queries.rs` (`all_queries_return_results`).

pub mod config;
pub mod error;
pub mod extract;
pub mod fetch;
mod guard;
pub mod reader;
pub mod search;

pub use config::FALLBACK_AGENTS;
pub use error::{EngineFailure, FetchError, SearchError};
pub use fetch::{Identity, Page, fetch_page};
pub use guard::is_public;
pub use reader::{PagePart, fetch, page_part, read_page};
pub use search::{
    Brave, SearchOptions, SearchReport, SearchResult, search, search_report, search_with,
    search_with_brave,
};
