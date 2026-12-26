//! The network capture `page_capture_network` (#13580; DOC-97 4.8, 7.5 amended).
//!
//! Why: a consumer needs the data a signed-in page loads (requests and
//! responses, child and cross-origin iframes included) without the capture
//! ever reaching the agent's context or keeping a credential; it is written
//! to a private file and only a summary returns (#13580).
//! What: [`validate`] checks the settings; [`run`] reserves the file
//! ([`resolve`], [`Sink::create`]), sends the settings with the lease's tab and
//! document to the worker's fixed capture (`extension/netcapture.js`), then
//! pulls the buffered entries in [`FETCH_OP`] batches under the 1 MiB frame
//! cap; an entry larger than a frame arrives as [`Parts`]. [`Capture`] rebuilds and redacts every entry again
//! (`pages_netcap_redact::entry`) before it writes it; any error drops the
//! [`Sink`], which removes the file. The reply is [`Capture::finish`]'s
//! summary only. [`extra_wait`] lets the broker wait out the window.
//! Test: `src/pages_netcap_tests.rs`; `page_capture_network_writes_a_redacted_file_and_returns_a_summary`,
//! `page_capture_network_leaves_no_file_when_the_worker_refuses` in `tests/parity_pages.rs`;
//! `page_capture_network_tool_returns_only_the_summary` in `tests/parity_mcp.rs`.

use std::path::Path;
use std::sync::Arc;

use crate::broker::Core;
use crate::entropy::uuid4;
use crate::grants::Grant;
use crate::pages::Stop;
pub use crate::pages_netcap_file::CAPTURE_WRITE_FAILED;
use crate::pages_netcap_file::{MAX_ENTRIES, Sink, resolve};
use crate::pages_netcap_redact::{Counts, Limits, entry};
use crate::pages_ops::{Leased, Ran, Session, hosted, leased, renew, send};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// The op name, on `agent.sock`, to the worker, and as the MCP tool.
pub const OP: &str = "page_capture_network";
/// The worker op that hands over one batch of buffered entries.
pub const FETCH_OP: &str = "page_capture_fetch";
/// Longest capture window, in milliseconds.
pub const MAX_WINDOW_MS: i64 = 60_000;
/// `window_ms` when the request leaves it out.
pub const DEFAULT_WINDOW_MS: i64 = 10_000;
/// Largest body kept, in bytes, and `max_body_bytes`' ceiling and default (#13580 R5: 2 MiB).
pub const MAX_BODY_BYTES: i64 = 2 * 1024 * 1024;
/// Seconds past the window the broker waits: the debugger turn, body reads and teardown.
pub const SLACK_S: f64 = 12.0;
/// When a capture ends before its window: no traffic, the top load, or the window alone.
pub const UNTIL: [&str; 3] = ["idle", "navigation", "window"];
/// Longest `url_filter`, in bytes.
const MAX_FILTER: usize = 512;
/// Longest `out_path`, in bytes.
const MAX_PATH: usize = 4096;

/// The optional settings and their defaults; `pages::validate` refuses any other field.
pub(crate) fn defaults() -> Vec<(&'static str, Json)> {
    vec![
        ("window_ms", Json::Int(DEFAULT_WINDOW_MS)),
        ("until", Json::from("idle")),
        ("include_bodies", Json::Bool(false)),
        ("url_filter", Json::Null),
        ("max_body_bytes", Json::Int(MAX_BODY_BYTES)),
        ("out_path", Json::Null),
        ("trace_id", Json::Null),
        ("reload", Json::Bool(false)), // #13580: reload is opt-in.
    ]
}

fn bad(field: &'static str) -> Refusal {
    Refusal::new("InvalidRequest").with("field", field)
}

fn int_within(value: Option<&Json>, low: i64, high: i64) -> bool {
    match value {
        None => true,
        Some(Json::Int(n)) => (low..=high).contains(n),
        Some(_) => false,
    }
}

fn boolean(request: &Json, key: &str) -> Option<bool> {
    match request.get(key) {
        None => Some(false),
        Some(Json::Bool(b)) => Some(*b),
        Some(_) => None,
    }
}

/// A printable string of 1 to `max` bytes, or null/absent.
fn text_ok(value: Option<&Json>, max: usize) -> Option<Option<&str>> {
    match value {
        None | Some(Json::Null) => Some(None),
        Some(Json::Str(s)) if (1..=max).contains(&s.len()) && !s.chars().any(char::is_control) => {
            Some(Some(s.as_str()))
        }
        Some(_) => None,
    }
}

/// `page_capture_network`'s settings, else `InvalidRequest` naming the field.
///
/// Why: settings are data only (DOC-97 4.2), and bodies are the riskiest part
/// of a capture, so they need a URL scope (#13580). What: `window_ms` 0 to
/// [`MAX_WINDOW_MS`]; `until` one of [`UNTIL`]; `include_bodies` and `reload`
/// booleans; `url_filter` null or 1 to 512 printable bytes, and required when
/// `include_bodies` is true; `max_body_bytes` 1 to [`MAX_BODY_BYTES`];
/// `out_path` null or an absolute path ending `.jsonl`; `trace_id` as DOC-97 4.7.
/// Any other op passes.
/// Test: `capture_settings_are_data_only_and_bodies_need_a_filter`.
pub(crate) fn validate(op: &str, request: &Json) -> Result<(), Refusal> {
    if op != OP {
        return Ok(());
    }
    if !int_within(request.get("window_ms"), 0, MAX_WINDOW_MS) {
        return Err(bad("window_ms"));
    }
    match request.get("until") {
        None => {}
        Some(Json::Str(u)) if UNTIL.contains(&u.as_str()) => {}
        Some(_) => return Err(bad("until")),
    }
    let bodies = boolean(request, "include_bodies").ok_or_else(|| bad("include_bodies"))?;
    let filter = text_ok(request.get("url_filter"), MAX_FILTER).ok_or_else(|| bad("url_filter"))?;
    // #13580: bodies only with a URL scope.
    if bodies && filter.is_none() {
        return Err(bad("url_filter"));
    }
    if !int_within(request.get("max_body_bytes"), 1, MAX_BODY_BYTES) {
        return Err(bad("max_body_bytes"));
    }
    let path = text_ok(request.get("out_path"), MAX_PATH).ok_or_else(|| bad("out_path"))?;
    if let Some(p) = path
        && !(p.starts_with('/') && p.ends_with(".jsonl"))
    {
        return Err(bad("out_path"));
    }
    match request.get("trace_id") {
        None | Some(Json::Null) => {}
        Some(Json::Str(id)) if crate::pages_timing::trace_ok(id) => {}
        Some(_) => return Err(bad("trace_id")),
    }
    boolean(request, "reload").ok_or_else(|| bad("reload"))?;
    Ok(())
}

/// Seconds past `PAGE_WAIT` the broker waits for a `page_capture_network`
/// reply: its window plus [`SLACK_S`]; none for any other op.
/// Test: `extra_wait_covers_the_capture_window`.
pub fn extra_wait(op: &str, args: &[(&str, Json)]) -> f64 {
    if op != OP {
        return 0.0;
    }
    let window = match args.iter().find(|(k, _)| *k == "window_ms") {
        Some((_, Json::Int(ms))) => (*ms).clamp(0, MAX_WINDOW_MS),
        _ => DEFAULT_WINDOW_MS,
    };
    window as f64 / 1000.0 + SLACK_S
}

fn given(request: &Json, key: &str, default: Json) -> Json {
    match request.get(key) {
        None | Some(Json::Null) => default,
        Some(v) => v.clone(),
    }
}

/// The worker command: the lease's tab and document and the settings; `out_path` and `trace_id` stay here.
fn command(claim: &Leased, request: &Json) -> Vec<(&'static str, Json)> {
    let document = claim.document.clone().map_or(Json::Null, Json::from);
    let mut args = vec![("tab", Json::Int(claim.tab)), ("document", document)];
    for (key, default) in defaults() {
        if !matches!(key, "out_path" | "trace_id") {
            args.push((key, given(request, key, default)));
        }
    }
    args
}

fn refused() -> Refusal {
    Refusal::new("BrowserRefused")
}

/// One capture being written: the file, the request's limits and the counts so far.
pub(crate) struct Capture {
    sink: Sink,
    limits: Limits,
    counts: Counts,
    seen: usize,
    cut: bool,
}

impl Capture {
    /// Reserve the file at `path` (0600, never over an existing one).
    pub(crate) fn create(path: &Path, limits: Limits) -> Result<Capture, Refusal> {
        Ok(Capture {
            sink: Sink::create(path)?,
            limits,
            counts: Counts::default(),
            seen: 0,
            cut: false,
        })
    }

    /// Redact and write one worker batch; returns how many entries it held.
    ///
    /// Why: the broker trusts no worker redaction (#13580). What: each entry
    /// goes through `pages_netcap_redact::entry`; a malformed one is
    /// `BrowserRefused` and the caller drops the capture, which removes the file.
    /// Test: `the_broker_pass_alone_strips_a_canary_from_every_place`, `a_redaction_error_leaves_no_file`.
    pub(crate) fn take(&mut self, batch: &Json) -> Result<usize, Refusal> {
        let Some(Json::Array(items)) = batch.get("entries") else {
            return Err(refused());
        };
        for raw in items {
            let seq = self.seen;
            self.seen += 1;
            let Some(line) = entry(raw, seq, &self.limits, &mut self.counts)? else {
                continue;
            };
            self.cut |= line.get("body_truncated") == Some(&Json::Bool(true));
            if !self.sink.push(&line)? {
                self.cut = true;
            }
        }
        Ok(items.len())
    }

    /// Keep the file and return the summary; `dropped` is the worker's own truncation.
    ///
    /// Test: `the_broker_pass_alone_strips_a_canary_from_every_place`.
    pub(crate) fn finish(self, dropped: bool) -> Result<Json, Refusal> {
        let path = self.sink.path().to_string_lossy().into_owned();
        let (counts, cut) = (self.counts, self.cut || dropped);
        let (bytes, entries, full) = self.sink.finish()?;
        let int = |n: u64| Json::Int(i64::try_from(n).unwrap_or(i64::MAX));
        Ok(Json::object([
            ("ok", Json::Bool(true)),
            ("path", Json::Str(path)),
            ("entries", int(entries as u64)),
            ("bytes", int(bytes)),
            ("truncated", Json::Bool(cut || full)),
            (
                "redactions",
                Json::object([
                    ("headers", int(counts.headers)),
                    ("query", int(counts.query)),
                    ("body_keys", int(counts.body_keys)),
                ]),
            ),
        ]))
    }
}

/// The worker's start reply: its capture handle, how many entries it holds, and whether it dropped any.
fn started(raw: &Json) -> Result<(String, usize, bool), Refusal> {
    let handle = raw.get("capture").and_then(Json::as_str);
    let handle = handle
        .filter(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(refused)?;
    let total = match raw.get("entries") {
        Some(Json::Int(n)) => usize::try_from(*n).ok().filter(|n| *n <= MAX_ENTRIES),
        _ => None,
    };
    let dropped = match raw.get("truncated") {
        Some(Json::Bool(b)) => *b,
        _ => return Err(refused()),
    };
    Ok((handle.to_owned(), total.ok_or_else(refused)?, dropped))
}

/// Largest entry, as JSON text, the worker may send in parts: two 2 MiB bodies, escaped, and the rest.
const MAX_PARTS_BYTES: usize = 12 * 1024 * 1024;
/// Least a non-final part advances its offset; the worker sends 150 000 units (#13580 F1).
const MIN_PART: i64 = 64 * 1024;

/// One entry too large for a frame, reassembled from the worker's `part` replies (#13580 R5).
///
/// Why: the native frame is 1 MiB and a kept body is up to 2 MiB, so one
/// entry may not fit a batch. What: each reply carries `part` (a slice of the
/// entry's JSON text), `part_end` (the worker's offset after it, which the
/// next fetch sends back as `offset`) and `part_total`; the text is parsed
/// once `part_end` reaches `part_total`. Offsets must advance, `part_total`
/// must not change, and the text stays under [`MAX_PARTS_BYTES`]. An empty
/// part, a total over the cap or a non-final part short of [`MIN_PART`] is refused.
/// Test: `an_entry_larger_than_a_frame_arrives_in_parts`,
/// `a_part_that_cannot_finish_the_entry_is_refused`.
#[derive(Default)]
pub(crate) struct Parts {
    offset: i64,
    total: i64,
    text: String,
}

impl Parts {
    /// `None` for an ordinary batch; `Some(None)` for a part with more to come; `Some(Some(entry))` when whole.
    pub(crate) fn add(&mut self, batch: &Json) -> Result<Option<Option<Json>>, Refusal> {
        let Some(chunk) = batch.get("part") else {
            return Ok(None);
        };
        let int = |k: &str| match batch.get(k) {
            Some(Json::Int(n)) => Some(*n),
            _ => None,
        };
        let (Json::Str(chunk), Some(end), Some(total)) =
            (chunk, int("part_end"), int("part_total"))
        else {
            return Err(refused());
        };
        let first = self.offset == 0;
        let fits = self.text.len() + chunk.len() <= MAX_PARTS_BYTES;
        if end <= self.offset || end > total || (!first && total != self.total) || !fits {
            return Err(refused());
        }
        // #13580 F1: a part is non-empty, its total under the cap, and a non-final part
        // advances by MIN_PART, so an entry ends within MAX_PARTS_BYTES / MIN_PART replies.
        let short = end < total && end - self.offset < MIN_PART;
        if chunk.is_empty() || total > MAX_PARTS_BYTES as i64 || short {
            return Err(refused());
        }
        self.text.push_str(chunk);
        (self.offset, self.total) = (end, total);
        if end < total {
            return Ok(Some(None));
        }
        let whole = Json::parse(self.text.as_bytes()).map_err(|_| refused())?;
        *self = Parts::default();
        Ok(Some(Some(whole)))
    }
}

/// Run `page_capture_network` on the session's lease (#13580).
///
/// Why: one bounded call that leaves a private file and returns its summary,
/// never its content. What: `leased` checks the lease; the file is reserved
/// before the worker runs, so a refused path costs no capture; the worker
/// captures for the window and answers [`started`]; the broker then fetches
/// every batch, [`Capture::take`] redacts and writes it, and the reply is
/// [`Capture::finish`]'s summary. On any refusal the [`Capture`] is dropped and
/// its file removed. Not journaled: a retry captures again into a new file.
/// Test: `page_capture_network_writes_a_redacted_file_and_returns_a_summary`,
/// `page_capture_network_leaves_no_file_when_the_worker_refuses` in `tests/parity_pages.rs`.
pub(crate) async fn run(
    core: &Arc<Core>,
    session: &Session,
    grant: &Grant,
    request: &Json,
) -> Result<Ran, Stop> {
    let claim = leased(core, session, grant, request)?;
    let trace = match request.get("trace_id") {
        Some(Json::Str(id)) => id.clone(),
        _ => uuid4(&*core.entropy),
    };
    let out = request.get("out_path").and_then(Json::as_str);
    let path = resolve(out, &trace, None)?;
    let limits = Limits {
        trace,
        bodies: request.get("include_bodies") == Some(&Json::Bool(true)),
        url_filter: request
            .get("url_filter")
            .and_then(Json::as_str)
            .map(str::to_owned),
        max_body: match request.get("max_body_bytes") {
            Some(Json::Int(n)) => usize::try_from(*n).unwrap_or(0),
            _ => MAX_BODY_BYTES as usize,
        },
        // #14102: taken before the worker starts, and told of every later set.
        masks: core.headers.watch(),
    };
    let mut capture = Capture::create(&path, limits)?;
    let raw = send(
        core,
        grant,
        claim.key(),
        &claim.peer,
        OP,
        command(&claim, request),
    )
    .await?;
    let (handle, total, dropped) = started(&raw)?;
    let (mut from, mut parts) = (0, Parts::default());
    while from < total {
        let args = vec![
            ("tab", Json::Int(claim.tab)),
            ("capture", Json::from(handle.as_str())),
            ("from", Json::Int(i64::try_from(from).unwrap_or(i64::MAX))),
            ("offset", Json::Int(parts.offset)),
        ];
        let batch = send(core, grant, claim.key(), &claim.peer, FETCH_OP, args).await?;
        let next = match batch.get("next") {
            Some(Json::Int(n)) => usize::try_from(*n).ok(),
            _ => None,
        };
        // #13580 R5: an entry over one frame arrives as its JSON text in parts.
        let held = match parts.add(&batch)? {
            Some(None) => {
                if next != Some(from) {
                    return Err(refused().into());
                }
                continue;
            }
            Some(Some(whole)) => {
                capture.take(&Json::object([("entries", Json::Array(vec![whole]))]))?
            }
            None if parts.offset == 0 => capture.take(&batch)?,
            None => return Err(refused().into()),
        };
        // A batch must advance by exactly what it held, so the loop ends within `total` rounds.
        match next {
            Some(n) if held > 0 && n == from + held && n <= total => from = n,
            _ => return Err(refused().into()),
        }
    }
    // #13580 C2: everything that can fail runs before `finish` keeps the file.
    let host = hosted(claim.origin.as_deref())?;
    let summary = capture.finish(dropped)?;
    renew(core, &claim.token);
    Ok((summary, Some(claim.tab), host))
}

/// Remove the file a `page_capture_network` reply names; any other op is untouched.
///
/// Why: a capture whose result line cannot be recorded, or whose grant ended
/// while it ran, returns an error, and an error must leave no file (#13580 C2).
/// What: called by `broker_agent::dispatch` on each error path after a
/// successful run; the path is the broker's own summary field.
/// Test: `page_capture_network_leaves_no_file_when_the_result_line_fails` in `tests/parity_pages.rs`.
pub(crate) fn discard(op: &str, reply: &Json) {
    if op == OP
        && let Some(Json::Str(path)) = reply.get("path")
    {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
#[path = "pages_netcap_tests.rs"]
mod tests;
