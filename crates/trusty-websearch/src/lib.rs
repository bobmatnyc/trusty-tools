//! Web search and page fetch, a port of Belluxx/sharp-search 1.1.1 (commit
//! ba28252, MIT; notice in `LICENSE-sharp-search`).
//!
//! Why: the research agent needs fresh search results and a page reader that
//! gets past common bot protection, as a library with no daemon or socket.
//! What: phase 1 (#12413 day-1 spike) holds only the fetch leg: one GET with
//! manual redirects through a primp client, and an HTML-to-text pass that
//! follows upstream's `fetch.py` rendering. Search back ends come later.
//! Test: `tests/bots_spike.rs` (`safari_only_bot_set`, network, ignored) and
//! the unit tests in `extract.rs`.

pub mod error;
pub mod extract;
pub mod fetch;

pub use error::FetchError;
pub use fetch::{FALLBACK_AGENTS, Identity, Page, fetch_page};
