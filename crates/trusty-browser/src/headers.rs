//! Extra request headers for one tab and one exact origin (`page_headers`, #14102).
//!
//! Why: some preview sites accept a test identity only through a request
//! header. The value is a secret, so it is named by a vault reference, and
//! the headers must end with the session or grant that set them.
//! What: [`tool_plan`] and [`frame_plan`] validate a call in the MCP process
//! and again in the broker; [`tool_frame`] joins a checked call with its
//! grants. [`ActiveHeaders::run`] resolves every value, records the set, and
//! only then sends one command to the extension. A set that did not provably
//! apply, or whose owner ended, is marked ending; [`ActiveHeaders::settle`]
//! clears it. When another session takes the tab, `headers_takeover.rs` clears
//! the set first and tells the session that made it. The record lives in
//! memory only. Refusals carry fixed tokens: no input, no value and no worker
//! text.
//!
//! Commands to the extension, op [`OP`]: `{tab, origin, headers:[{name,
//! value}]}` replaces the tab's whole set; `{tab, origin:null, headers:[]}`
//! clears it. The result is `{active: <number of headers in force>}`. The
//! extension must:
//!
//! - run the commands of one tab, and its own removals, in arrival order
//!   through one queue, so a clear always applies after an earlier set and no
//!   removal overlaps an install;
//! - check that the port and the grant a set came with still stand, right
//!   before it installs the rules and again after, so a late set leaves
//!   nothing after a cleanup;
//! - apply a set wholly or not at all, and answer only once it is in force;
//! - remove its rules itself on a clear, when the tab closes, the grant ends,
//!   the port closes or the debugger detaches, and as the first step of every
//!   start of its worker, before it connects;
//! - refuse every page op on a tab whose set it cannot confirm as removed,
//!   with `HeadersFailed`, until a removal is confirmed or the tab closes, and
//!   keep that state over a lost port and a restart of its worker. The record
//!   here is gone after a dropped connection, so only the extension can (N1);
//! - accept a clear for a grant it no longer knows;
//! - answer within 7 s, before the broker's wait ends, and never with a code
//!   in `refusal::UNFINISHED`: the broker reads that as no answer and drops
//!   the connection;
//! - answer `TabNotFound` only when the tab is gone and `InvalidOperation`
//!   only when it has no such op, since either counts as cleared;
//!   `HeadersUnsupported` when Chrome lacks the feature and `HeadersFailed`
//!   when Chrome refused the change; fixed codes only, never Chrome's text, a
//!   name or a value, and none of them in a log or in storage;
//! - in a capture, mask the values before its own redaction rules, both in
//!   bodies (as parsed JSON) and in the URL, headers and `status_text`; match
//!   the spellings `pages_netcap_masks.rs` lists; bound every scan, since the
//!   page controls the text; and keep every value a running capture has seen
//!   until that capture ends, a cleared one included. The broker's mask is the
//!   second check and cannot find a value that was already cut.
//!
//! Known delay (#14102 D3): Chrome can stop the extension's worker, which
//! closes the port but keeps the rules. The record here is gone then, and the
//! rules stay until the worker starts again, up to about a minute (its
//! reconnect alarm), whatever ends meanwhile. They go to the target origin
//! only.
//!
//! On `agent.sock` the op stays out of `refusal::MUTATING`: that list needs a
//! `request_id`, and a retry carries new grant tokens, so the journal would
//! answer `Conflict`. A set replaces the whole set, so it can be repeated.
//! Test: `headers_tests.rs`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use trusty_secrets::{SecretKey, SecretValue, SiteOrigin};

use crate::headers_grant::{Resolve, Token, VaultFault, reference};
use crate::pages_netcap_masks::CaptureMasks;
use crate::pyjson::Json;
use crate::refusal::{PAGE_ERRORS, Refusal, UNFINISHED};

// #14102: the change of a tab's session, split off for the line cap.
#[path = "headers_takeover.rs"]
pub(crate) mod takeover;

/// The op name, on `agent.sock`, to the worker, and as the MCP tool.
pub(crate) const OP: &str = "page_headers";
/// Most headers one tab may carry.
pub(crate) const MAX_HEADERS: usize = 4;
/// Longest header name, in bytes.
const MAX_NAME: usize = 64;
/// Longest header value, in bytes.
const MAX_VALUE: usize = 8 * 1024;
/// What the agent tells the user when a site is not listed, or the project has
/// its own vault or backend setting: the server refuses both with one kind.
// #14102: no home path, which is wrong where the config directory is another one.
const LIST_NEXT: &str = "ask the user to list this origin for this key in secrets.header_sites of the trusty-common/config.yaml of their own account, then repeat the call; if it is listed already, the project has its own vault or backend setting, and header sites work only with the default ones";
/// What the agent tells the user when the secrets service has no site check.
const UPDATE_NEXT: &str =
    "ask the user to update trusty-secrets: the running version cannot check the site";

/// Names never set, besides every `proxy-`, `sec-` and `access-control-` name:
/// the browser owns them, or they change how a request is framed or routed.
const FORBIDDEN: [&str; 24] = [
    "accept-charset",
    "accept-encoding",
    "connection",
    "content-encoding",
    "content-length",
    "cookie",
    "cookie2",
    "date",
    "dnt",
    "expect",
    "host",
    "http2-settings",
    "keep-alive",
    "origin",
    "permissions-policy",
    "referer",
    "set-cookie",
    "set-cookie2",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "upgrade-insecure-requests",
    "via",
];

/// Why a call was refused. `Copy`, so it can hold no input.
///
/// Test: `no_refusal_repeats_the_input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum HeaderFault {
    /// Not `https://host[:port]` or loopback `http://host[:port]` as a browser writes it.
    #[error("origin_not_exact")]
    Origin,
    /// An `http` site that is not this machine.
    #[error("origin_needs_https")]
    PlainHttp,
    /// `headers` is not a list of the contract's objects.
    #[error("headers_malformed")]
    Shape,
    /// More than [`MAX_HEADERS`].
    #[error("too_many_headers")]
    TooMany,
    /// Not a header name of at most [`MAX_NAME`] bytes.
    #[error("name_invalid")]
    Name,
    /// A name the browser owns.
    #[error("name_forbidden")]
    ForbiddenName,
    /// The same name twice, in any case.
    #[error("name_repeated")]
    RepeatedName,
    /// The vault's value cannot be a header value.
    #[error("value_unusable")]
    Value,
    /// The reference or its grant failed.
    #[error(transparent)]
    Vault(#[from] VaultFault),
}

impl HeaderFault {
    /// The refusal frame: a fixed code, field and reason.
    pub(crate) fn refusal(self) -> Refusal {
        let (code, field) = match self {
            HeaderFault::Origin | HeaderFault::PlainHttp => ("InvalidRequest", "origin"),
            HeaderFault::Value => ("SecretRefused", "headers"),
            HeaderFault::Vault(VaultFault::NotAReference | VaultFault::PinnedReference) => {
                ("InvalidRequest", "headers")
            }
            HeaderFault::Vault(_) => ("SecretRefused", "headers"),
            _ => ("InvalidRequest", "headers"),
        };
        Refusal::new(code)
            .with("field", field)
            .with("reason", self.to_string())
    }
}

/// `raw` as the one origin the headers go to, in the form a browser writes it.
///
/// Why: the extension builds its URL filter from this text and the secrets
/// server compares it with the user's list, so both must take one spelling.
/// What: [`SiteOrigin`]'s own check, the server's: `https`, or `http` for
/// `127.0.0.1` and `localhost` only; nothing is rewritten. A plain `http` site
/// has a reason of its own.
/// Test: `only_an_exact_origin_is_accepted`.
fn site(raw: &str) -> Result<SiteOrigin, HeaderFault> {
    SiteOrigin::new(raw).map_err(|_| {
        let rest = raw.strip_prefix("http://").unwrap_or_default();
        let host = rest.split(':').next().unwrap_or_default();
        let local = ["127.0.0.1", "localhost"].contains(&host);
        if !local && SiteOrigin::new(&format!("https://{rest}")).is_ok() {
            HeaderFault::PlainHttp
        } else {
            HeaderFault::Origin
        }
    })
}

/// The refusal of `key` for `origin`, by the grant or by the read.
///
/// Why: only the user can list a site, so the agent must be able to say which.
/// What: [`HeaderFault::refusal`]; an unlisted site adds the key's name, the
/// origin and `next`, all of them checked names, never a value.
/// Test: `an_unlisted_site_names_the_key_and_the_origin`.
pub(crate) fn key_refusal(fault: VaultFault, key: &SecretKey, origin: &SiteOrigin) -> Refusal {
    let refusal = HeaderFault::Vault(fault).refusal();
    match fault {
        VaultFault::SiteNotListed => refusal
            .with("key", key.as_str())
            .with("origin", origin.as_str())
            .with("next", LIST_NEXT),
        VaultFault::ServiceTooOld => refusal.with("next", UPDATE_NEXT),
        _ => refusal,
    }
}

/// `raw` as a settable header name.
///
/// Test: `forbidden_and_malformed_names_are_refused`.
fn header_name(raw: &str) -> Result<String, HeaderFault> {
    let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    if raw.len() > MAX_NAME
        || !raw.bytes().all(token)
        || !raw.bytes().any(|b| b.is_ascii_alphanumeric())
    {
        return Err(HeaderFault::Name);
    }
    let lower = raw.to_ascii_lowercase();
    let family = ["proxy-", "sec-", "access-control-"];
    if FORBIDDEN.contains(&lower.as_str()) || family.iter().any(|p| lower.starts_with(p)) {
        return Err(HeaderFault::ForbiddenName);
    }
    Ok(raw.to_owned())
}

/// One header asked for: its name, its vault key, and `G`, the grant.
#[derive(Debug, Clone)]
pub(crate) struct Wanted<G> {
    pub(crate) name: String,
    pub(crate) key: SecretKey,
    grant: G,
}

/// A validated call.
#[derive(Debug, Clone)]
pub(crate) enum Plan<G> {
    /// `headers` was empty: clear the tab.
    Clear,
    /// Replace the tab's set.
    Set {
        /// The one origin the headers go to.
        origin: SiteOrigin,
        /// 1 to [`MAX_HEADERS`] headers, no name twice.
        headers: Vec<Wanted<G>>,
    },
}

/// The MCP tool's arguments: `{name, value_ref}` per header.
///
/// Why: a literal is refused in the agent's own process, before any grant or
/// frame. Test: `a_literal_value_is_refused_on_both_sides`.
pub(crate) fn tool_plan(args: &Json) -> Result<Plan<()>, HeaderFault> {
    plan(args, &["name", "value_ref"], |_| Ok(()))
}

/// The `agent.sock` frame: `{name, value_ref, grant}` per header.
///
/// Why: the broker trusts no caller to have validated.
/// Test: `a_literal_value_is_refused_on_both_sides`, `a_frame_needs_a_grant_per_header`.
pub(crate) fn frame_plan(request: &Json) -> Result<Plan<Token>, HeaderFault> {
    plan(request, &["name", "value_ref", "grant"], |header| {
        let raw = header.get("grant").and_then(Json::as_str);
        Ok(Token::parse(raw.ok_or(HeaderFault::Shape)?)?)
    })
}

fn plan<G>(
    request: &Json,
    fields: &[&str],
    grant: impl Fn(&Json) -> Result<G, HeaderFault>,
) -> Result<Plan<G>, HeaderFault> {
    let Some(Json::Array(items)) = request.get("headers") else {
        return Err(HeaderFault::Shape);
    };
    if items.is_empty() {
        return Ok(Plan::Clear);
    }
    if items.len() > MAX_HEADERS {
        return Err(HeaderFault::TooMany);
    }
    let origin = request.get("origin").and_then(Json::as_str);
    let origin = site(origin.ok_or(HeaderFault::Origin)?)?;
    let mut headers: Vec<Wanted<G>> = Vec::with_capacity(items.len());
    for item in items {
        // An unknown field, `value` included, is refused, not ignored.
        if !crate::pairing::key_set_is(item, fields) {
            return Err(HeaderFault::Shape);
        }
        let text = |k| item.get(k).and_then(Json::as_str).ok_or(HeaderFault::Shape);
        let name = header_name(text("name")?)?;
        if headers.iter().any(|h| h.name.eq_ignore_ascii_case(&name)) {
            return Err(HeaderFault::RepeatedName);
        }
        let key = reference(text("value_ref")?)?;
        let grant = grant(item)?;
        headers.push(Wanted { name, key, grant });
    }
    Ok(Plan::Set { origin, headers })
}

/// The `origin` and `headers` fields of the `agent.sock` frame.
///
/// What: pairs each header with its grant, in order; a count that differs is
/// refused. Test: `a_tool_call_round_trips_to_the_broker`.
pub(crate) fn tool_frame(
    plan: &Plan<()>,
    grants: &[Token],
) -> Result<Vec<(&'static str, Json)>, HeaderFault> {
    let (origin, headers) = match plan {
        Plan::Clear => (Json::Null, &[][..]),
        Plan::Set { origin, headers } => (Json::from(origin.as_str()), &headers[..]),
    };
    if headers.len() != grants.len() {
        return Err(HeaderFault::Vault(VaultFault::GrantRefused));
    }
    let rows = headers.iter().zip(grants).map(|(h, grant)| {
        Json::object([
            ("name", Json::from(h.name.as_str())),
            ("value_ref", Json::Str(format!("secret://{}", h.key))),
            ("grant", Json::from(grant.expose())),
        ])
    });
    Ok(vec![
        ("origin", origin),
        ("headers", Json::Array(rows.collect())),
    ])
}

/// One header with its value; `Debug` redacts the value.
#[derive(Debug, Clone)]
struct Header {
    name: String,
    value: SecretValue,
}

/// A vault value as a header value.
///
/// Why: CR, LF or NUL would forge a header, and an outer space is trimmed on
/// the wire, so an echo would not match the exact value the capture masks.
/// What: 1 to [`MAX_VALUE`] printable ASCII bytes, no outer space.
/// Test: `an_unusable_value_is_refused_without_echo`.
fn usable(value: &SecretValue) -> bool {
    let text = value.expose();
    (1..=MAX_VALUE).contains(&text.len())
        && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && text.trim().len() == text.len()
}

/// Every value of a set, or the first refusal; blocking.
///
/// Why: a value may leave only for a site the user listed for its key. What:
/// each read names `origin`, the one the command carries, so the secrets
/// server refuses an unlisted site and a grant made for another site or for
/// none. No refusal is tried again, and the values already read are dropped.
/// Test: `one_failed_header_refuses_the_whole_call_and_sends_nothing`,
/// `every_read_names_the_origin_of_its_own_command`.
fn resolve_all(
    origin: &SiteOrigin,
    wanted: &[Wanted<Token>],
    vault: &dyn Resolve,
) -> Result<Vec<Header>, Refusal> {
    wanted
        .iter()
        .map(|want| {
            let value = vault
                .resolve(&want.key, origin, &want.grant)
                .map_err(|fault| key_refusal(fault, &want.key, origin))?;
            if !usable(&value) {
                return Err(HeaderFault::Value.refusal());
            }
            Ok(Header {
                name: want.name.clone(),
                value,
            })
        })
        .collect()
}

/// The tab a set belongs to and who set it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Owner {
    /// The worker connection the tab id is valid on.
    pub generation: String,
    /// The tab.
    pub tab: i64,
    /// The grant the call ran under.
    pub grant: String,
    /// The agent session that called.
    pub session: u64,
}

/// One command for the worker. No `Debug`: `args` may hold the values.
pub(crate) struct Command {
    /// The worker, tab and grant to send it to and under.
    pub to: Owner,
    /// The [`OP`] arguments.
    pub args: Vec<(&'static str, Json)>,
}

/// The worker connections, as this module uses them; the tests fake it.
pub(crate) trait Worker {
    /// Do the owner's grant, session, worker connection and lease all still stand?
    ///
    /// `GrantEnded` ends the agent's session, so it means only that the grant
    /// or the session is gone; a lost connection alone is `BrowserDisconnected`,
    /// and a lease this session no longer has on the tab is `StaleLease`.
    ///
    /// Takeover order: a session claims the tab first, then calls
    /// [`ActiveHeaders::take_over`]; a set is recorded first, then calls this.
    /// So either this refuses the set, or the takeover finds it.
    ///
    /// Teardown order: this must be an error first; then, under the same
    /// broker lock, comes [`ActiveHeaders::end_session`],
    /// [`ActiveHeaders::end_grant`] or [`ActiveHeaders::worker_gone`]; then
    /// [`ActiveHeaders::settle`] is spawned. In another order a set can begin
    /// between the two steps and never be marked as ending.
    fn live(&self, owner: &Owner) -> Result<(), Refusal>;
    /// Send one [`OP`] command and await its result.
    async fn send(&self, command: Command) -> Result<Json, Refusal>;
    /// Close the connection `generation` now.
    fn drop_connection(&self, generation: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Sent, or about to be, and not confirmed.
    Sending,
    /// The worker confirmed it.
    Live,
    /// Another session is taking the tab; its owner still stands and is told.
    Taken,
    /// Its owner ended or its command failed; the worker must clear the tab.
    Ending,
}

/// One set in the record; `Debug` redacts the values.
#[derive(Debug, Clone)]
struct Entry {
    id: u64,
    owner: Owner,
    origin: SiteOrigin,
    headers: Vec<Header>,
    stage: Stage,
}

#[derive(Default)]
struct State {
    next: u64,
    entries: Vec<Entry>,
    /// Running captures; each keeps every name and value it was told of.
    captures: Vec<Weak<CaptureMasks>>,
    /// Sets another session's takeover ended, until their session is told.
    cleared: Vec<takeover::Cleared>,
}

/// The headers in force, in memory only, so a broker restart leaves none.
///
/// Why: the values must stay known for masking until the worker has confirmed
/// that they are gone. What: an entry has no lease, so a lease release or
/// expiry cannot end it; [`Self::take_over`] does, for another session.
/// [`Self::end_session`], [`Self::end_grant`] and
/// [`Self::end_tab`] mark entries for [`Self::settle`]; [`Self::tab_closed`]
/// and [`Self::worker_gone`] drop them, because nobody is left to clear: the
/// extension removes its rules itself, a stopped one at its next start (see
/// the module doc).
/// Test: `headers_end_with_their_session_or_grant`,
/// `a_closed_tab_or_lost_worker_drops_its_headers`.
/// No `Debug`: printing it would take the lock its caller may hold.
#[derive(Default)]
pub(crate) struct ActiveHeaders {
    state: Mutex<State>,
    /// One command at a time, so a late clear cannot remove a newer set.
    gate: tokio::sync::Mutex<()>,
}

/// The arguments of one [`OP`] command.
fn args(tab: i64, origin: Json, headers: Vec<Json>) -> Vec<(&'static str, Json)> {
    vec![
        ("tab", Json::Int(tab)),
        ("origin", origin),
        ("headers", Json::Array(headers)),
    ]
}

/// The agent's reply: names, never values.
fn done(owner: &Owner, origin: Json, names: Vec<Json>) -> Json {
    Json::object([
        ("ok", Json::Bool(true)),
        ("tab", Json::Int(owner.tab)),
        ("origin", origin),
        ("headers", Json::Array(names)),
    ])
}

/// A worker refusal cut to its known code.
///
/// Why: a detail field is worker text, which could repeat a value.
/// Test: `a_worker_refusal_keeps_only_its_code`.
fn worker_refusal(exc: &Refusal) -> Refusal {
    let code = exc.code.as_str();
    if PAGE_ERRORS.contains(&code) || UNFINISHED.contains(&code) {
        Refusal::new(code)
    } else {
        Refusal::new("BrowserRefused")
    }
}

/// Did the command end with no answer, so that it may still run?
///
/// `BrowserDisconnected` is what a lost reply reads for an op outside
/// `MUTATING`. Test: `a_set_with_no_answer_drops_the_connection`.
fn unanswered(exc: &Refusal) -> bool {
    UNFINISHED.contains(&exc.code.as_str())
}

/// Does the worker report exactly `count` headers in force?
fn confirms(result: &Json, count: usize) -> bool {
    matches!(result.get("active"), Some(Json::Int(n)) if usize::try_from(*n) == Ok(count))
}

impl ActiveHeaders {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The masks of a capture that starts now.
    ///
    /// Why: the file must hide the values of every tab, since a page can show
    /// one tab's value in another. What: holds every recorded set, one still
    /// ending included, and is told of each later set while it is held.
    /// Test: `a_capture_running_at_a_clear_still_masks`,
    /// `a_capture_learns_of_a_set_made_while_it_runs`.
    pub(crate) fn watch(&self) -> Arc<CaptureMasks> {
        let masks = Arc::new(CaptureMasks::default());
        let mut state = self.state();
        for header in state.entries.iter().flat_map(|e| &e.headers) {
            masks.add(&header.name, &header.value);
        }
        state.captures.retain(|c| c.strong_count() > 0);
        state.captures.push(Arc::downgrade(&masks));
        masks
    }

    /// Record a set, and tell the running captures, before it is sent.
    fn begin(&self, owner: &Owner, origin: SiteOrigin, headers: Vec<Header>) -> u64 {
        let mut state = self.state();
        for capture in state.captures.iter().filter_map(Weak::upgrade) {
            for header in &headers {
                capture.add(&header.name, &header.value);
            }
        }
        state.next += 1;
        let id = state.next;
        state.entries.push(Entry {
            id,
            owner: owner.clone(),
            origin,
            headers,
            stage: Stage::Sending,
        });
        id
    }

    /// The worker confirmed set `id`, which replaced the tab's older sets.
    ///
    /// `false` when its owner ended while the command ran: the caller must
    /// clear the tab. Test: `a_session_that_ends_during_the_command_leaves_no_headers`.
    fn confirm(&self, id: u64) -> bool {
        let mut state = self.state();
        let Some(entry) = state.entries.iter_mut().find(|e| e.id == id) else {
            return false;
        };
        if entry.stage != Stage::Sending {
            return false;
        }
        entry.stage = Stage::Live;
        let owner = entry.owner.clone();
        state
            .entries
            .retain(|e| e.id == id || !same_tab(&e.owner, &owner));
        true
    }

    /// Mark the entries `which` picks; `true` when there was one to settle.
    fn end(&self, which: impl Fn(&Owner) -> bool) -> bool {
        let mut any = false;
        for entry in self.state().entries.iter_mut() {
            if which(&entry.owner) {
                entry.stage = Stage::Ending;
                any = true;
            }
        }
        any
    }

    /// The agent session ended, however it ended; follow with [`Self::settle`].
    ///
    /// Call it after [`Worker::live`] became an error for the session.
    /// Test: `headers_end_with_their_session_or_grant`.
    pub(crate) fn end_session(&self, session: u64) -> bool {
        self.state().cleared.retain(|c| c.session != session);
        self.end(|o| o.session == session)
    }

    /// The grant ended; follow with [`Self::settle`].
    ///
    /// Call it after [`Worker::live`] became an error for the grant.
    /// Test: `headers_end_with_their_session_or_grant`.
    pub(crate) fn end_grant(&self, grant: &str) -> bool {
        self.end(|o| o.grant == grant)
    }

    /// Another op answered that the tab is gone; follow with [`Self::settle`].
    ///
    /// Why: Chrome also refuses some tab calls while the tab is open, so the
    /// record goes only once a clear is confirmed.
    /// Test: `a_tab_reported_gone_clears_its_headers` in `tests/parity_pages.rs`.
    pub(crate) fn end_tab(&self, generation: &str, tab: i64) -> bool {
        self.end(|o| o.generation == generation && o.tab == tab)
    }

    /// Run one unchecked `page_headers` frame.
    ///
    /// Why: every value must resolve before the browser hears anything, and a
    /// set that may have applied must be recorded and cleared. What: validates;
    /// resolves off the runtime; records; refuses with the error of
    /// [`Worker::live`] when the owner ended meanwhile; sends and confirms. A refused or unconfirmed command
    /// clears the tab, older set included. A set with no answer may still
    /// apply, so its clear could be confirmed too early: it drops the
    /// connection instead, and sends no clear. The reply is built here:
    /// `{ok, tab, origin, headers:[names]}`.
    /// Test: `a_set_is_sent_once_and_replies_without_the_value`,
    /// `a_failed_command_clears_the_tab`,
    /// `a_cancelled_header_set_names_the_user` in `tests/parity_pages/headers.rs`,
    /// `a_set_with_no_answer_drops_the_connection`, `one_command_is_in_flight_at_a_time`,
    /// `a_session_that_ends_at_the_owner_check_leaves_no_headers`,
    /// `a_grant_that_ends_during_the_read_sends_nothing`.
    pub(crate) async fn run(
        &self,
        owner: &Owner,
        request: &Json,
        vault: Arc<dyn Resolve + Send + Sync>,
        worker: &impl Worker,
    ) -> Result<Json, Refusal> {
        let (origin, wanted) = match frame_plan(request).map_err(HeaderFault::refusal)? {
            Plan::Set { origin, headers } => (origin, headers),
            Plan::Clear => {
                let _gate = self.gate.lock().await;
                // The tab may be another session's by now, and so its headers.
                worker.live(owner)?;
                self.end(|o| same_tab(o, owner));
                // #12983: the clear ran, but the user has the tab.
                if let Some(cancelled) = self.send_clear(owner, worker).await? {
                    return Err(cancelled);
                }
                return Ok(done(owner, Json::Null, Vec::new()));
            }
        };
        let names = wanted.iter().map(|w| Json::from(w.name.as_str())).collect();
        let to = origin.clone();
        let headers = tokio::task::spawn_blocking(move || resolve_all(&to, &wanted, &*vault))
            .await
            .map_err(|_| HeaderFault::Vault(VaultFault::Unavailable).refusal())??;
        let _gate = self.gate.lock().await;
        let count = headers.len();
        let args = args(
            owner.tab,
            Json::from(origin.as_str()),
            headers.iter().map(Header::wire).collect(),
        );
        let reply = done(owner, Json::from(origin.as_str()), names);
        // #14102: recorded before the owner check and the send, so an owner that
        // ends at any later point, or a lost reply, still finds the entry.
        let id = self.begin(owner, origin, headers);
        if let Err(gone) = worker.live(owner) {
            self.state().entries.retain(|e| e.id != id);
            return Err(gone);
        }
        let to = owner.clone();
        let refused = match worker.send(Command { to, args }).await {
            Ok(result) if confirms(&result, count) => {
                if self.confirm(id) {
                    return Ok(reply);
                }
                // An owner that still stands lost only the tab (`end_tab`).
                let gone = worker.live(owner).err();
                gone.unwrap_or_else(|| Refusal::new("TabNotFound"))
            }
            Ok(_) => Refusal::new("BrowserRefused"),
            Err(exc) if unanswered(&exc) => {
                worker.drop_connection(&owner.generation);
                self.worker_gone(&owner.generation);
                return Err(worker_refusal(&exc));
            }
            Err(exc) => worker_refusal(&exc),
        };
        self.end(|o| same_tab(o, owner));
        // A clear that fails has already dropped the connection.
        let cleared = self.send_clear(owner, worker).await;
        if refused.code == crate::refusal::TAB_CANCELLED {
            let named = cleared.ok().flatten();
            return Err(named.unwrap_or_else(|| {
                refused
                    .with("tab", owner.tab)
                    .with("reason", crate::refusal::USER_CANCELLED)
                    .with("next", crate::refusal::CANCEL_NEXT)
            }));
        }
        Err(refused)
    }

    /// Clear one tab; a clear that is not confirmed drops the connection.
    ///
    /// Why: headers must not outlive their owner because a command failed, and
    /// the extension removes every rule when its port closes, or at its next
    /// start if it was stopped. It refuses the tab to every session until
    /// Chrome confirmed that.
    /// Test: `a_refused_clear_drops_the_connection`,
    /// `a_tab_or_op_the_worker_does_not_have_counts_as_cleared`.
    ///
    /// `Some` is the refusal for an agent's own clear of a tab the user
    /// cancelled (#12983); the clear is confirmed all the same.
    async fn send_clear(
        &self,
        to: &Owner,
        worker: &impl Worker,
    ) -> Result<Option<Refusal>, Refusal> {
        let command = Command {
            to: to.clone(),
            args: args(to.tab, Json::Null, Vec::new()),
        };
        let mut cancelled = None;
        let refused = match worker.send(command).await {
            Ok(result) if confirms(&result, 0) => {
                cancelled = crate::refusal::cancelled_result(&result, to.tab)
                    .map(|r| r.with("reason", crate::refusal::USER_CANCELLED));
                None
            }
            Ok(_) => Some(Refusal::new("BrowserRefused")),
            // A closed tab, or an extension without the op, holds no rule.
            Err(exc) if ["TabNotFound", "InvalidOperation"].contains(&exc.code.as_str()) => None,
            Err(exc) => Some(worker_refusal(&exc)),
        };
        let Some(refused) = refused else {
            self.tab_closed(&to.generation, to.tab);
            return Ok(cancelled);
        };
        worker.drop_connection(&to.generation);
        self.worker_gone(&to.generation);
        Err(refused)
    }

    /// Clear every tab whose headers ended.
    ///
    /// Test: `headers_end_with_their_session_or_grant`.
    pub(crate) async fn settle(&self, worker: &impl Worker) {
        let _gate = self.gate.lock().await;
        loop {
            // Read again each time: a dropped connection removes entries too.
            let due = self
                .state()
                .entries
                .iter()
                .find(|e| e.stage == Stage::Ending)
                .map(|e| e.owner.clone());
            let Some(owner) = due else { return };
            // Either arm of the clear removes the tab's entries.
            let _ = self.send_clear(&owner, worker).await;
        }
    }
}

impl Header {
    /// The one place a value becomes frame text.
    fn wire(&self) -> Json {
        Json::object([
            ("name", Json::from(self.name.as_str())),
            ("value", Json::from(self.value.expose())),
        ])
    }
}

fn same_tab(a: &Owner, b: &Owner) -> bool {
    a.generation == b.generation && a.tab == b.tab
}

#[cfg(test)]
#[path = "headers_tests.rs"]
mod tests;
