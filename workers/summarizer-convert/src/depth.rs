//! Whether Xberg's HTML converter dropped text that is nested too deep.
//!
//! Why (#14378): html-to-markdown-rs skips every node at level 1,024 or
//! deeper. It says so in a warning on its result, which Xberg 1.3.10
//! discards, and in a `tracing` event, which reaches this process. Counting
//! tags here instead would be a second parser that disagrees with the first:
//! it closes, moves and repairs elements by HTML's rules, so 1,534 nested
//! custom elements lose nothing and 1,024 nested `div`s do.
//!
//! What: [`watch`] installs a `tracing` subscriber that listens for that one
//! event and nothing else. The converter names its limit in the event, so no
//! number is written here. Only events inside an `extract_html` span count:
//! Xberg opens one for each HTML page or attachment it extracts, and
//! [`page`] opens one for a direct call. Xberg also converts the HTML body of
//! an EML file but takes its text from another parser, which has no such
//! limit; that conversion has no span, so a deep body is not refused.
//!
//! The span and event names are not an API. [`signal_works`] converts a small
//! page with a limit of one level and expects the event, so a build whose
//! Xberg no longer gives the signal refuses HTML instead of cutting it.
//! Test: `workers/summarizer-convert/tests/depth.rs`,
//! `a_lowered_limit_is_reported_once`

use std::fmt::Debug;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, EnteredSpan, Id, Record};
use tracing::subscriber::{Interest, SetGlobalDefaultError};
use tracing::{Event, Level, Metadata, Subscriber};
use xberg::ConversionOptions;
use xberg::core::config::{ExtractInput, ExtractionConfig};

/// The target of html-to-markdown-rs's conversion events.
const EVENT_TARGET: &str = "html_to_markdown::convert";
/// The field that only the depth event has: the limit it stopped at.
const LIMIT_FIELD: &str = "max_depth";
/// Xberg's span around the extraction of one HTML page or attachment.
const PAGE_SPAN: &str = "extract_html";

/// The limit a conversion stopped at; 0 when none has since [`reached`].
static REACHED: AtomicU64 = AtomicU64::new(0);
/// Open [`PAGE_SPAN`]s. Process-wide, not per thread: Xberg converts HTML of
/// 512 KB or more on a thread of its own while the span's thread waits.
static OPEN_PAGES: AtomicUsize = AtomicUsize::new(0);

/// Listens for the depth event; every other span and event stays disabled.
struct DepthListener;

impl DepthListener {
    fn wants(meta: &Metadata<'_>) -> bool {
        if meta.is_span() {
            meta.name() == PAGE_SPAN
        } else {
            meta.target() == EVENT_TARGET && meta.fields().field(LIMIT_FIELD).is_some()
        }
    }
}

impl Subscriber for DepthListener {
    fn register_callsite(&self, meta: &'static Metadata<'static>) -> Interest {
        if Self::wants(meta) {
            Interest::always()
        } else {
            Interest::never()
        }
    }

    fn enabled(&self, meta: &Metadata<'_>) -> bool {
        Self::wants(meta)
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        Some(Level::DEBUG.into())
    }

    /// Every span here is a [`PAGE_SPAN`], and only their number matters, so
    /// they share one id.
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if OPEN_PAGES.load(Ordering::SeqCst) > 0 {
            event.record(&mut LimitVisitor);
        }
    }

    fn enter(&self, _: &Id) {
        OPEN_PAGES.fetch_add(1, Ordering::SeqCst);
    }

    fn exit(&self, _: &Id) {
        OPEN_PAGES.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Stores the event's limit in [`REACHED`].
struct LimitVisitor;

impl Visit for LimitVisitor {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == LIMIT_FIELD {
            REACHED.store(value, Ordering::SeqCst);
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn Debug) {}
}

/// Starts listening. Call once, before the first conversion.
pub fn watch() -> Result<(), SetGlobalDefaultError> {
    tracing::subscriber::set_global_default(DepthListener)
}

/// Marks a direct converter call as a page, until the guard drops.
pub fn page() -> EnteredSpan {
    // The macro takes the name as a literal only; it is `PAGE_SPAN`.
    tracing::debug_span!("extract_html").entered()
}

/// The limit that a page converted since the last call reached, if one did.
pub fn reached() -> Option<u64> {
    match REACHED.swap(0, Ordering::SeqCst) {
        0 => None,
        limit => Some(limit),
    }
}

/// Whether this build's converter gives the signal; checked once.
///
/// What: extracts a page of two levels with a limit of one, through Xberg as
/// documents go, and expects [`reached`] to name that limit.
/// Test: `a_lowered_limit_is_reported_once`
pub fn signal_works(rt: &tokio::runtime::Runtime, cfg: &ExtractionConfig) -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        let cfg = ExtractionConfig {
            html_options: Some(ConversionOptions {
                max_depth: Some(1),
                ..ConversionOptions::default()
            }),
            ..cfg.clone()
        };
        let page = b"<p>a</p>".to_vec();
        let input = ExtractInput::from_bytes(page, "text/html", Some("input.html".to_string()));
        // Only the signal matters; the answer has no text by design.
        let _ = rt.block_on(xberg::extract(input, &cfg));
        reached() == Some(1)
    })
}

/// The refusal's message: names the limit and that no text is returned.
pub fn refusal(limit: u64) -> String {
    format!(
        "the HTML is nested deeper than the {limit} levels the converter reads; \
         it would drop the text below them, so no text is returned"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One test, because the listener and its state are process-wide.
    #[test]
    fn a_lowered_limit_is_reported_once() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let convert = || {
            let options = ConversionOptions {
                max_depth: Some(3),
                ..ConversionOptions::default()
            };
            let page = "<div>a<div>b<div>c<div>d</div></div></div></div>";
            xberg::extraction::convert_html_to_markdown(page, Some(options), None).unwrap()
        };
        assert!(!convert().contains('d'), "the limit does not cut the page");
        assert_eq!(reached(), None, "nothing listens yet");
        watch().unwrap();
        convert();
        assert_eq!(reached(), None, "a conversion outside a page counted");
        let open = page();
        convert();
        drop(open);
        assert_eq!(reached(), Some(3));
        assert_eq!(reached(), None, "reported twice");
        assert!(signal_works(&rt, &ExtractionConfig::default()));
        assert_eq!(reached(), None, "the check leaves its own report behind");
    }
}
