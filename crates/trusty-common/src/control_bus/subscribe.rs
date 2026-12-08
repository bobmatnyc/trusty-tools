//! The subscribe half of the event-bus wire contract (ADR-0065, DOC-73 §4.4).
//!
//! Why: ADR-0065 runs the bus as its own `trusty-events` daemon, and no other
//!      crate links that daemon's library (decision 1). Producers and readers
//!      meet it only on its socket, so the socket's path and the
//!      `events.subscribe { since_seq, filters }` method are a contract between
//!      independently installed binaries. Decision 3 puts that contract here,
//!      beside the envelope it carries, so the daemon (#9075) and console's
//!      client (#9076) build against one definition.
//! What: The service and method names, [`events_socket_path`] and its
//!       override variable [`TRUSTY_EVENTS_SOCKET_ENV`], the request
//!       params ([`SubscribeParams`]), the server-side predicate
//!       ([`SubscribeFilter`]) and the streamed response item
//!       ([`SubscribeItem`]). Types only: the request frame that needs the
//!       UDS envelope lives in `subscribe_frame.rs`, behind the `uds` feature.
//!       Request types reject unknown fields, so a filter the server does not
//!       understand fails instead of silently widening the subscription.
//!       Response items accept unknown fields, so a newer daemon can add one
//!       without breaking an older client. An unknown item `type` is an
//!       error, so a new kind is sent only to a client that asked for it,
//!       as `heartbeat_ms` asks for [`SubscribeItem::Heartbeat`] (#10071,
//!       DOC-73 §3.3).
//! Test: `super::subscribe_tests`.

// #9075: new module, PR1 of epic #9074. The `trusty-events` daemon serves it
// from PR2; console's client follows in #9076.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::action::{ActionEvent, Actor};
use super::envelope::{HarnessEvent, HarnessPayload};
use super::event_id::EventId;
use super::filter::Filter;
use super::lifecycle::HarnessSource;

/// The bus daemon's service name: its data-dir name and its socket's stem.
pub const EVENTS_SERVICE: &str = "trusty-events";

/// The streaming JSON-RPC method a reader opens on the bus socket.
pub const METHOD_EVENTS_SUBSCRIBE: &str = "events.subscribe";

/// The environment variable that names the `trusty-events` socket (#12453).
///
/// Why: a process that runs with its own data directory (the assistants
/// console) resolves `<its data dir>/trusty-events/trusty-events.sock`, where
/// no bus listens, and reads a healthy bus as down. This names the real socket
/// while the data directory stays separate.
/// What: when set, [`events_socket_path`] and [`events_dial_socket_path`]
/// return its value byte for byte and create nothing. The value must be an
/// absolute UTF-8 path with no surrounding whitespace that does not end in `/`
/// and is not an existing directory; anything else is an error naming this
/// variable, never a fall-back to the default path. Unlike
/// `TRUSTY_SEARCH_SOCKET` and `TRUSTY_ANALYZE_SOCKET`, an empty or blank value
/// is an error, not "unset". The dial's trust checks still apply to the path.
/// Test: `events_socket_override_wins_and_creates_nothing`,
/// `events_socket_override_rejects_a_bad_value`,
/// `a_bad_events_socket_value_never_falls_back_to_the_default`.
pub const TRUSTY_EVENTS_SOCKET_ENV: &str = "TRUSTY_EVENTS_SOCKET";

/// Resolve the `trusty-events` socket, which producers and readers both dial.
///
/// Why: ADR-0065 decision 2 names the socket after the bus, not its host, and
/// requires every client to resolve it through this one helper. A producer and
/// a reader that each spelled the path would drift, and the daemon would read
/// as down to whichever spelled it wrong (the #4246 class).
/// What: the value of [`TRUSTY_EVENTS_SOCKET_ENV`] when it is set, creating
/// nothing. Otherwise [`crate::daemon_addr::daemon_socket_path`] for
/// [`EVENTS_SERVICE`], that is `<data dir>/trusty-events/trusty-events.sock`.
/// It mirrors that helper exactly, including the ADR-0032 rules it carries: a
/// UDS path, never a TCP port, redirectable in tests through
/// `TRUSTY_DATA_DIR_OVERRIDE`, and unconditional so a caller that only prints
/// the path compiles no socket code. Resolving the default path creates the
/// data directory, as the mirrored helper does.
///
/// # Errors
///
/// A set [`TRUSTY_EVENTS_SOCKET_ENV`] whose value is not a usable socket path;
/// the message names the variable and the fault. Otherwise whatever
/// [`crate::daemon_addr::daemon_socket_path`] returns: the data directory could
/// not be resolved or created, passed through unchanged.
///
/// Test: `events_socket_path_is_named_after_the_bus`,
/// `events_socket_path_unset_override_is_the_default`,
/// `events_socket_override_wins_and_creates_nothing`.
pub fn events_socket_path() -> anyhow::Result<PathBuf> {
    // #12453: an operator-named socket wins and creates nothing.
    if let Some(socket) = events_socket_override()? {
        return Ok(socket);
    }
    crate::daemon_addr::daemon_socket_path(EVENTS_SERVICE)
}

/// [`events_socket_path`] for a dialer: the same path, no directory created.
///
/// Why: a created data dir is 0755, which the dial's 0700 trust check refuses
/// (#11667). The bus's bind side keeps [`events_socket_path`].
/// What: the [`TRUSTY_EVENTS_SOCKET_ENV`] value when set, as
/// [`events_socket_path`]; otherwise the no-create default.
///
/// # Errors
///
/// As [`events_socket_path`], minus the directory creation.
///
/// Test: `events_dial_socket_path_matches_and_creates_nothing`,
/// `events_socket_override_wins_and_creates_nothing`.
pub fn events_dial_socket_path() -> anyhow::Result<PathBuf> {
    // #12453: the override wins here too.
    if let Some(socket) = events_socket_override()? {
        return Ok(socket);
    }
    // #11667: dial lookup, creates nothing.
    crate::daemon_addr::daemon_socket_path_no_create(EVENTS_SERVICE)
}

/// [`TRUSTY_EVENTS_SOCKET_ENV`] read from the process environment.
fn events_socket_override() -> anyhow::Result<Option<PathBuf>> {
    parse_events_socket_override(std::env::var_os(TRUSTY_EVENTS_SOCKET_ENV).as_deref())
}

/// Check a [`TRUSTY_EVENTS_SOCKET_ENV`] value without touching the environment.
///
/// Why: #12453 — a value the operator set but got wrong must fail loudly. A
/// silent fall-back would dial a socket the operator did not name.
/// What: `None` (unset) is `Ok(None)`. A usable value is returned unchanged.
/// Rejected, each with an error naming the variable: not valid Unicode, empty
/// or only whitespace, leading or trailing whitespace, relative, ending in
/// `/`, or naming an existing directory (checked without following a link).
/// Nothing is created.
/// Test: `events_socket_override_rejects_a_bad_value`.
pub(super) fn parse_events_socket_override(raw: Option<&OsStr>) -> anyhow::Result<Option<PathBuf>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let Some(value) = raw.to_str() else {
        anyhow::bail!(
            "{TRUSTY_EVENTS_SOCKET_ENV} is not valid Unicode ({:?}); set it to an absolute UTF-8 socket path",
            raw.to_string_lossy()
        );
    };
    anyhow::ensure!(
        !value.trim().is_empty(),
        "{TRUSTY_EVENTS_SOCKET_ENV} is set but empty; unset it to use the default socket, or set it to an absolute socket path"
    );
    anyhow::ensure!(
        value.trim() == value,
        "{TRUSTY_EVENTS_SOCKET_ENV} has leading or trailing whitespace ({value:?}); the path is used exactly as given"
    );
    let path = Path::new(value);
    anyhow::ensure!(
        path.is_absolute(),
        "{TRUSTY_EVENTS_SOCKET_ENV} must be an absolute path (got {value:?})"
    );
    anyhow::ensure!(
        !value.ends_with('/'),
        "{TRUSTY_EVENTS_SOCKET_ENV} ends in '/' and so names a directory, not a socket (got {value:?})"
    );
    anyhow::ensure!(
        !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir()),
        "{TRUSTY_EVENTS_SOCKET_ENV} names an existing directory, not a socket (got {value:?})"
    );
    Ok(Some(path.to_path_buf()))
}

/// The params of one `events.subscribe` request.
///
/// Why: DOC-73 §4.3 — a reader that opens mid-session replays what it missed
/// from the durable log, then follows the live ring. `since_seq` is that
/// resume point, and it is also how a client reconnects without a gap after a
/// hang-up or a [`SubscribeItem::Gap`].
/// What: `since_seq: None` streams live events only. `Some(n)` first replays
/// every retained event with `seq > n`, in `seq` order, then streams live;
/// `Some(0)` replays everything retained. `since_id` is the id of the event
/// the reader holds at `since_seq`; the bus refuses a resume with `n > 0`
/// whose `since_id` is absent or names a different event, because a `seq` it
/// handed out but never logged can be assigned again after a crash, and
/// resuming past the new event would skip it silently (#9075). `filters` is
/// applied server-side and defaults to match-all, so `{}` is a valid request.
/// `heartbeat_ms: Some(n)` asks the bus to send [`SubscribeItem::Heartbeat`]
/// at once and then every `n` ms; the bus refuses `n` outside
/// [`HEARTBEAT_MS_MIN`]`..=`[`HEARTBEAT_MS_MAX`]. Absent, no heartbeat is sent
/// and the stream is what it was before #10071. Unknown fields are rejected.
/// Test: `subscribe_params_golden_roundtrip`,
/// `subscribe_params_since_id_golden_roundtrip`,
/// `subscribe_params_heartbeat_ms_golden_roundtrip`,
/// `subscribe_params_empty_object_is_live_and_match_all`,
/// `subscribe_params_rejects_an_unknown_field`,
/// `subscribe_params_rejects_a_mistyped_field`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscribeParams {
    /// Replay events after this bus `seq` before streaming live ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_seq: Option<u64>,
    /// The id of the event at `since_seq`, which the bus checks before it
    /// resumes (#9075: additive, 0.64.0 is unpublished).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_id: Option<EventId>,
    /// Which events to deliver. Defaults to every event.
    #[serde(default)]
    pub filters: SubscribeFilter,
    /// Ask for a heartbeat every this many ms (#10071: opt-in liveness).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heartbeat_ms: Option<u64>,
}

/// The shortest `heartbeat_ms` the bus accepts (#10071).
///
/// Why: `0` would turn the heartbeat into a busy loop; 100 ms still leaves
/// room for a one-shot health probe that asks for 500 ms.
pub const HEARTBEAT_MS_MIN: u64 = 100;

/// The longest `heartbeat_ms` the bus accepts, one hour (#10071).
///
/// Why: a longer interval proves nothing a reader could wait for, and an
/// absurd value is more likely a unit mistake than a request.
pub const HEARTBEAT_MS_MAX: u64 = 3_600_000;

/// A conjunctive (AND) filter over `HarnessEvent`s that crosses the socket.
///
/// Why: DOC-73 §4.4 — filters apply server-side, so a wall display following
/// one session is not sent every event. [`Filter`] cannot cross a socket: its
/// `domains` are `&'static str` and it is not serde. This is its owned, serde
/// twin, extended with the `kind` and `actor` axes §4.4 names.
/// What: each axis is optional and `None` does not constrain. `source`,
/// `session` and `domains` mean exactly what they mean on [`Filter`].
/// `kind` matches an `Action` payload's kind tag (`"file"`, `"tool"`, ...).
/// `actor` matches an `Action` payload's actor: an agent's `name` or
/// `agent_id`, or the literal `"operator"` or `"system"`. An event that is not
/// an `Action` has neither a kind nor an actor, so it never matches a `kind`
/// or `actor` constraint, as an event with no session never matches a
/// `session` constraint. Values are not checked against a closed set, so a
/// newer client's kind matches nothing on an older daemon; field names are, and
/// an unknown one is a deserialisation error.
/// Test: `subscribe_filter_golden_roundtrip`,
/// `subscribe_filter_agrees_with_filter`,
/// `subscribe_filter_kind_axis_keeps_only_that_action_kind`,
/// `subscribe_filter_actor_axis_keeps_only_that_actor`,
/// `subscribe_filter_rejects_an_unknown_field`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscribeFilter {
    /// Only events from this harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<HarnessSource>,
    /// Only events carrying exactly this session key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Only events whose payload domain is in this list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domains: Option<Vec<String>>,
    /// Only `Action` events of this kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Only `Action` events performed by this actor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
}

impl SubscribeFilter {
    /// Whether `ev` satisfies every constraint present in this filter.
    ///
    /// Why: the daemon runs this per event per subscriber, and a client can run
    /// the same predicate over a replay it already holds; one definition keeps
    /// both answers equal.
    /// What: returns `false` on the first set axis `ev` fails; see the type's
    /// doc for each axis. Agrees with [`Filter::matches`] on the three axes
    /// both carry.
    /// Test: `subscribe_filter_agrees_with_filter`,
    /// `subscribe_filter_kind_axis_keeps_only_that_action_kind`,
    /// `subscribe_filter_actor_axis_keeps_only_that_actor`.
    pub fn matches(&self, ev: &HarnessEvent) -> bool {
        if let Some(source) = self.source
            && source != ev.source
        {
            return false;
        }
        if let Some(session) = &self.session
            && ev.session.as_deref() != Some(session.as_str())
        {
            return false;
        }
        if let Some(domains) = &self.domains
            && !domains.iter().any(|d| d == ev.payload.domain())
        {
            return false;
        }
        let action = match &ev.payload {
            HarnessPayload::Action(action) => Some(action),
            _ => None,
        };
        if let Some(kind) = &self.kind
            && action.map(ActionEvent::kind) != Some(kind.as_str())
        {
            return false;
        }
        if let Some(actor) = &self.actor
            && !action.is_some_and(|a| actor_matches(&a.meta().actor, actor))
        {
            return false;
        }
        true
    }
}

/// Whether `actor` is the one a filter's `actor` value names.
fn actor_matches(actor: &Actor, wanted: &str) -> bool {
    match actor {
        Actor::Agent { name, agent_id } => name == wanted || agent_id == wanted,
        Actor::Operator => wanted == "operator",
        Actor::System => wanted == "system",
    }
}

/// [`Filter`] carried onto the wire, one axis for one axis.
impl From<&Filter> for SubscribeFilter {
    fn from(filter: &Filter) -> Self {
        Self {
            source: filter.source,
            session: filter.session.clone(),
            domains: filter
                .domains
                .as_ref()
                .map(|domains| domains.iter().map(|d| (*d).to_string()).collect()),
            kind: None,
            actor: None,
        }
    }
}

/// One item of an `events.subscribe` stream: the `result` of each
/// `"stream":"item"` frame.
///
/// Why: DOC-73 §4.3 — ring overflow is reported, never silent, and a reader
/// must tell a replayed, durable event from a live one whose write may still be
/// in flight. A bare `HarnessEvent` can say neither.
/// What: internally tagged on `type`. `Event` carries the event, whose `seq` is
/// the bus's own, and `persisted`: `true` when it was read back from the
/// durable log, `false` on live fan-out. `Gap` says the subscriber fell behind
/// the ring and `skipped` events were not delivered; the reader resubscribes
/// with `since_seq` set to the last `seq` it holds to recover them from the
/// log. `Heartbeat` is sent only to a subscription that set `heartbeat_ms`:
/// it says the bus is alive and `head` is its last assigned `seq`; it carries
/// no event and never moves a reader's resume point (#10071). Unknown fields
/// are ignored; an unknown `type` or a missing field is an error, which is
/// why a new kind needs an opt-in. `#[non_exhaustive]` so a later item type
/// is not a Rust-API break.
/// Test: `subscribe_item_event_golden_roundtrip`,
/// `subscribe_item_gap_golden_roundtrip`,
/// `subscribe_item_heartbeat_golden_roundtrip`,
/// `subscribe_item_ignores_an_unknown_field`,
/// `subscribe_item_rejects_a_malformed_item`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SubscribeItem {
    /// One event, replayed or live.
    Event {
        /// The event, with the `seq` the bus assigned on ingest. Boxed so a
        /// `Gap` is not the size of an event; the wire shape is unchanged.
        event: Box<HarnessEvent>,
        /// `true` when replayed from the durable log.
        persisted: bool,
    },
    /// The subscriber lagged the ring and missed this many events.
    Gap {
        /// How many events were not delivered.
        skipped: u64,
    },
    /// The bus is alive (#10071). Sent only when `heartbeat_ms` was set.
    Heartbeat {
        /// The bus's last assigned `seq`, read under its ring lock.
        head: u64,
    },
}
