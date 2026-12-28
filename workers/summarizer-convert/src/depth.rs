//! Whether Xberg's HTML converter dropped text that is nested too deep.
//!
//! Why (#14378): html-to-markdown-rs skips every node at level 1,024 or
//! deeper. It says so in a warning on its result, which Xberg 1.3.10
//! discards, and in a `tracing` event, which reaches this process. Counting
//! tags here instead would be a second parser that disagrees with the first:
//! it closes, moves and repairs elements by HTML's rules, so 1,534 nested
//! custom elements lose nothing and 1,024 nested `div`s do.
//!
//! What: [`watch`] installs a `tracing` subscriber that listens for that
//! event, which names the limit, so no number is written here. The converter
//! has two more events with the same field, for an `svg` or `math` element
//! that it writes out as markup only in part; they also name the element, in
//! a `tag` field, and do not count.
//!
//! Xberg opens an `extract_html` span for each HTML page or attachment. The
//! only plain conversion outside one is of a mail's HTML body. For an EML or
//! MSG file its text is not used: Xberg reads the body again with another
//! parser that has no such limit. For a PST file attached to an EML file it
//! is used, when a message has only an HTML body, and the converter's report
//! is the same, so there a deep body is still cut without an error. An event
//! counts inside such a span, and in every conversion that is not known to
//! be plain: Markdown pages, EPUB chapters and PDF text that holds tags. The
//! converter's own span carries the output format.
//!
//! These names are not an API. [`signal_works`] converts a small page with a
//! limit of one level to plain text and expects the event, which proves the
//! event and the `extract_html` span. The format needs no check: when it is
//! missing, every event counts, so more is refused and nothing is cut.
//! Test: `workers/summarizer-convert/tests/depth.rs`,
//! `a_lowered_limit_is_reported_once`

use std::cell::Cell;
use std::fmt::Debug;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// #14378: `tracing-core`, not `tracing`: only it exports `Current`.
use tracing_core::dispatcher::{Dispatch, SetGlobalDefaultError, set_global_default};
use tracing_core::field::{Field, Visit};
use tracing_core::span::{Attributes, Current, Id, Record};
use tracing_core::{Event, Interest, LevelFilter, Metadata, Subscriber};
use xberg::ConversionOptions;
use xberg::core::config::{ExtractInput, ExtractionConfig, OutputFormat};

/// The target of html-to-markdown-rs's conversion events, and the name of
/// its span around one conversion.
const CONVERT: &str = "html_to_markdown::convert";
/// The depth event's field for the limit it stopped at.
const LIMIT_FIELD: &str = "max_depth";
/// The field that only the events about one `svg` or `math` element have.
const ELEMENT_FIELD: &str = "tag";
/// The conversion span's field for the output format, and its plain value.
const FORMAT_FIELD: &str = "output_format";
const PLAIN_FORMAT: &str = "Plain";
/// Xberg's span around the extraction of one HTML page or attachment.
const PAGE_SPAN: &str = "extract_html";

/// Span ids: one per kind, because only the number of open spans matters.
const PAGE_ID: u64 = 1;
const CONVERT_ID: u64 = 2;

/// The limit a conversion stopped at; 0 when none has since [`reached`].
static REACHED: AtomicU64 = AtomicU64::new(0);
/// Open [`PAGE_SPAN`]s. Process-wide, not per thread: Xberg converts HTML of
/// 512 KB or more on a thread of its own while the span's thread waits.
static OPEN_PAGES: AtomicUsize = AtomicUsize::new(0);
/// The conversion span's description, which [`Current`] must carry.
static CONVERT_META: OnceLock<&'static Metadata<'static>> = OnceLock::new();

thread_local! {
    /// Open [`CONVERT`] spans. A conversion and its events share a thread.
    static CONVERSIONS: Cell<usize> = const { Cell::new(0) };
    /// Whether the current conversion has said that its output is plain.
    static PLAIN: Cell<bool> = const { Cell::new(false) };
}

/// Listens for the depth event; every other span and event stays disabled.
struct DepthListener;

impl DepthListener {
    fn wants(meta: &Metadata<'_>) -> bool {
        if meta.is_span() {
            meta.name() == PAGE_SPAN || meta.name() == CONVERT
        } else {
            meta.target() == CONVERT
                && meta.fields().field(LIMIT_FIELD).is_some()
                && meta.fields().field(ELEMENT_FIELD).is_none()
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

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::DEBUG)
    }

    fn new_span(&self, span: &Attributes<'_>) -> Id {
        if span.metadata().name() == PAGE_SPAN {
            return Id::from_u64(PAGE_ID);
        }
        CONVERT_META.get_or_init(|| span.metadata());
        Id::from_u64(CONVERT_ID)
    }

    /// The converter records its format after it has entered its span.
    fn record(&self, span: &Id, values: &Record<'_>) {
        if span.into_u64() == CONVERT_ID {
            values.record(&mut FormatVisitor);
        }
    }

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        if OPEN_PAGES.load(Ordering::SeqCst) > 0 || !PLAIN.get() {
            event.record(&mut LimitVisitor);
        }
    }

    fn enter(&self, span: &Id) {
        if span.into_u64() == PAGE_ID {
            OPEN_PAGES.fetch_add(1, Ordering::SeqCst);
        } else {
            CONVERSIONS.set(CONVERSIONS.get() + 1);
            PLAIN.set(false);
        }
    }

    fn exit(&self, span: &Id) {
        if span.into_u64() == PAGE_ID {
            OPEN_PAGES.fetch_sub(1, Ordering::SeqCst);
        } else {
            CONVERSIONS.set(CONVERSIONS.get().saturating_sub(1));
            PLAIN.set(false);
        }
    }

    /// The converter records its format through `Span::current`, which is
    /// disabled unless this names the open span.
    fn current_span(&self) -> Current {
        match CONVERT_META.get() {
            Some(meta) if CONVERSIONS.get() > 0 => Current::new(Id::from_u64(CONVERT_ID), meta),
            _ => Current::none(),
        }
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

/// Stores in [`PLAIN`] whether the conversion's format is plain.
struct FormatVisitor;

impl Visit for FormatVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == FORMAT_FIELD {
            PLAIN.set(format!("{value:?}") == PLAIN_FORMAT);
        }
    }
}

/// Starts listening. Call once, before the first conversion.
pub fn watch() -> Result<(), SetGlobalDefaultError> {
    set_global_default(Dispatch::new(DepthListener))
}

/// The limit that a conversion since the last call reached, if one did.
pub fn reached() -> Option<u64> {
    match REACHED.swap(0, Ordering::SeqCst) {
        0 => None,
        limit => Some(limit),
    }
}

/// Whether this build's converter gives the signal; checked once.
///
/// What: extracts a page of two levels with a limit of one to plain text,
/// through Xberg as documents go, and expects [`reached`] to name that limit.
/// Test: `a_lowered_limit_is_reported_once`
pub fn signal_works(rt: &tokio::runtime::Runtime, cfg: &ExtractionConfig) -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        let cfg = ExtractionConfig {
            // Plain counts only inside the page span, so this checks both.
            output_format: OutputFormat::Plain,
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

/// The refusal's message: names the limit, what a level is, and that no text
/// is returned.
pub fn refusal(limit: u64) -> String {
    format!(
        "the HTML is nested deeper than the {limit} levels the converter reads \
         (each element is a level, so a nested table or list uses several); \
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
        let convert = |format| {
            let options = ConversionOptions {
                max_depth: Some(3),
                ..ConversionOptions::default()
            };
            let page = "<div>a<div>b<div>c<div>d</div></div></div></div>";
            xberg::extraction::convert_html_to_markdown(page, Some(options), Some(format)).unwrap()
        };
        let text = convert(OutputFormat::Markdown);
        assert!(!text.contains('d'), "the limit does not cut the page");
        assert_eq!(reached(), None, "nothing listens yet");
        watch().unwrap();
        convert(OutputFormat::Markdown);
        assert_eq!(reached(), Some(3));
        assert_eq!(reached(), None, "reported twice");
        convert(OutputFormat::Plain);
        assert_eq!(reached(), None, "plain text outside a page counted");
        convert(OutputFormat::Markdown);
        assert_eq!(reached(), Some(3), "the plain conversion left its format");
        assert!(signal_works(&rt, &ExtractionConfig::default()));
        assert_eq!(reached(), None, "the check leaves its own report behind");
    }
}
