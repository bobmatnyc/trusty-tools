//! `get_train_schedule` + `get_train_alerts` — MTA Metro-North real-time
//! departures and service alerts (epic #3052).
//!
//! Why: Izzie's `izzie-metro-north` skill promises live train times and
//! service alerts with no API key, but the tools it names never existed. This
//! implements both against the MTA Metro-North GTFS-Realtime feed. The feed is
//! keyless as of 2023; if a deployment sits behind a gateway that still wants a
//! key, `MTA_API_KEY` is sent as `x-api-key` when set and simply omitted
//! otherwise (graceful degradation, never hardcoded). The feed URL itself is
//! overridable via `IZZIE_MNR_GTFS_RT_URL`.
//! What: `GetTrainScheduleTool` resolves origin/destination station names to
//! GTFS stop_ids (see `stations`), decodes the protobuf feed (see `gtfs_rt`),
//! and returns the next upcoming departures — with assigned track and, when a
//! destination is given, the downstream arrival. `GetTrainAlertsTool` returns
//! active alerts, optionally filtered to one line. Both emit structured JSON.
//! #12981: both read a [`FeedSource`] (an assistant skill's config, or the
//! env); each departure and arrival time is marked `live` or `scheduled`
//! from the feed's own fields, and a failed fetch names its cause. The client
//! follows a redirect only to the same https origin, so `x-api-key` never
//! leaves the feed's origin.
//! Test: The HTTP-free feed->output mappers are unit-tested against decoded
//! `Feed` fixtures; the fetch path runs against loopback stubs
//! (`a_redirect_to_another_origin_is_not_followed_with_the_key`); the live
//! feed is an `#[ignore]` integration test.

use std::time::Duration;

use async_trait::async_trait;
use chrono::TimeZone;
use chrono_tz::America::New_York;
use serde_json::{Value, json};

use super::gtfs_rt::{Feed, StopRelationship, StopTimeUpdate, decode_feed};
use super::stations::{Station, match_station, route_matches_line, route_name};
use crate::tools::traits::{ToolExecutor, ToolResult};

/// Default keyless MNR GTFS-Realtime feed (overridable via env). The feed
/// carries trip updates AND service alerts, so both tools read the same URL.
/// #12679: the old `Dataservice/mnrtrpke.pb` path answers HTTP 403; `%2F` is
/// part of this path and is sent as written.
/// Test: `default_feed_url_is_the_mtagtfsfeeds_path_sent_as_written`,
/// `ask::skills::tests::the_repo_skill_unit_loads_with_the_real_loader`.
pub(crate) const DEFAULT_FEED_URL: &str =
    "https://api-endpoint.mta.info/Dataservice/mtagtfsfeeds/mnr%2Fgtfs-mnr";
const FEED_URL_ENV: &str = "IZZIE_MNR_GTFS_RT_URL";
/// The gateway-key variable; #12981: also the only one a skill may name.
pub(crate) const API_KEY_ENV: &str = "MTA_API_KEY";
/// Redirect hops a feed fetch follows, all on the same https origin.
const MAX_REDIRECTS: usize = 10;

/// Resolve the feed URL from env, falling back to the keyless default.
fn feed_url() -> String {
    std::env::var(FEED_URL_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_FEED_URL.to_string())
}

/// Where a train tool reads the feed: the URL, and the NAME of the
/// environment variable that may hold a gateway key (never the key itself).
///
/// Why: #12981 — an assistant-owned skill carries this in its own config, so
/// two assistants can point at different feeds without a process-wide env.
/// What: [`FeedSource::from_env`] is the pre-#12981 env-driven source.
/// Test: `feed_request_uses_the_configured_url_and_key_variable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedSource {
    pub url: String,
    pub api_key_env: Option<String>,
}

impl FeedSource {
    /// `IZZIE_MNR_GTFS_RT_URL` (or the default URL) and `MTA_API_KEY`.
    pub fn from_env() -> Self {
        Self {
            url: feed_url(),
            api_key_env: Some(API_KEY_ENV.to_string()),
        }
    }
}

/// A feed fetch that produced no feed bytes.
///
/// Why: #12981 — an HTTP 403 must read as a feed failure naming the status,
/// never as "no trains" or as an unreachable service.
/// Test: `a_forbidden_feed_is_reported_as_a_feed_failure`,
/// `a_real_http_error_status_is_a_feed_failure_naming_it`,
/// `an_empty_feed_is_a_feed_failure_not_an_empty_timetable`.
#[derive(Debug, thiserror::Error)]
pub enum FeedError {
    #[error("the feed answered HTTP {0}")]
    Status(reqwest::StatusCode),
    #[error("the feed could not be reached: {0}")]
    Transport(#[from] reqwest::Error),
    // #12981: an empty body or a dead feed decodes to zero trip updates.
    #[error("the feed held no trip updates")]
    NoTripUpdates,
}

/// The tool result for a failed feed fetch: an error naming the cause.
/// Test: `a_forbidden_feed_is_reported_as_a_feed_failure`.
pub fn feed_failure(error: &FeedError) -> ToolResult {
    ToolResult::err(format!(
        "Metro-North feed failed: {error}. No departures or alerts could be read; \
         this is a feed failure, not an empty timetable."
    ))
}

/// The GET for `source`; `lookup` reads an environment variable by name.
///
/// Why: #12981 — proves the configured URL and key-variable name reach the
/// request without a network call.
/// What: sends `x-api-key` only when `source.api_key_env` names a variable
/// that `lookup` resolves to a non-blank value.
/// Test: `feed_request_uses_the_configured_url_and_key_variable`.
pub fn feed_request(
    client: &reqwest::Client,
    source: &FeedSource,
    lookup: impl Fn(&str) -> Option<String>,
) -> reqwest::RequestBuilder {
    let mut req = client.get(&source.url);
    if let Some(name) = source.api_key_env.as_deref()
        && let Some(key) = lookup(name)
        && !key.trim().is_empty()
    {
        req = req.header("x-api-key", key);
    }
    req
}

/// What the feed says about one stop time: `live` or `scheduled`.
///
/// Why: #12981 — each quoted time carries a marker true to the feed. The only
/// evidence of a non-realtime time is the feed's own `NO_DATA` for that stop;
/// a time with a delay, or a bare realtime time, is `live`.
/// Test: `each_time_carries_a_marker_true_to_the_feed`.
pub fn time_data(relationship: Option<StopRelationship>) -> &'static str {
    match relationship {
        Some(StopRelationship::NoData) => "scheduled",
        _ => "live",
    }
}

/// The stop's time and that event's delay, departure first or arrival first.
fn stop_time(stu: &StopTimeUpdate, departure_first: bool) -> Option<(i64, Option<i32>)> {
    let departure = stu.departure.map(|t| (t, stu.departure_delay));
    let arrival = stu.arrival.map(|t| (t, stu.arrival_delay));
    if departure_first {
        departure.or(arrival)
    } else {
        arrival.or(departure)
    }
}

/// True unless the feed says the train skips this stop (#12981).
fn served(stu: &StopTimeUpdate) -> bool {
    stu.relationship != Some(StopRelationship::Skipped)
}

/// Format a Unix epoch (seconds) as Eastern-time `HH:MM`.
///
/// Why: Metro-North schedules are always quoted in Eastern time; the feed
/// carries UTC epochs.
/// What: Converts via `America/New_York` (handles DST). Returns `None` for a
/// non-representable timestamp rather than panicking.
/// Test: `format_eastern_hhmm_known_epoch`.
pub fn format_eastern_hhmm(epoch: i64) -> Option<String> {
    New_York
        .timestamp_opt(epoch, 0)
        .single()
        .map(|dt| dt.format("%H:%M").to_string())
}

/// Parsed `get_train_schedule` arguments after station resolution.
struct ScheduleQuery {
    from: &'static Station,
    to: Option<&'static Station>,
    line: Option<String>,
    limit: usize,
}

/// The soonest relevant departure from a station within one trip.
struct Departure {
    trip_id: Option<String>,
    route_id: Option<String>,
    depart_epoch: i64,
    depart_delay: Option<i32>,
    depart_data: &'static str,
    track: Option<String>,
    arrive_epoch: Option<i64>,
    arrive_delay: Option<i32>,
    arrive_data: Option<&'static str>,
}

/// #12981: the meaning of `depart_data` / `arrive_data`, sent with each schedule.
const TIME_DATA_LEGEND: &str = "live = a realtime time from the MTA feed; \
     scheduled = the feed says it has no realtime data for that stop";

/// Build the schedule result from a decoded feed (pure — no I/O).
///
/// Why: Separating feed->JSON shaping from the HTTP fetch makes the departure
/// selection, downstream-arrival matching, line filtering, sorting, and
/// limiting all unit-testable against a hand-built `Feed`.
/// What: For each trip, finds the origin stop with a future departure
/// (`>= now_epoch`); when a destination is set, keeps only trips that also
/// serve it later in the sequence and records that arrival; applies the
/// optional line filter; sorts by departure time; truncates to `limit`.
/// #12981: each time carries [`time_data`]'s marker and its feed delay; a
/// stop the feed marks SKIPPED is never an origin or a destination; the
/// destination comes after the origin in travel order (`travels_after`).
/// Test: `build_schedule_orders_filters_and_limits`,
/// `build_schedule_requires_downstream_destination`,
/// `each_time_carries_a_marker_true_to_the_feed`,
/// `an_inbound_trip_is_not_a_grand_central_to_stamford_departure`.
pub fn build_schedule(
    feed: &Feed,
    from: &Station,
    to: Option<&Station>,
    line: Option<&str>,
    limit: usize,
    now_epoch: i64,
) -> Value {
    let mut departures: Vec<Departure> = Vec::new();

    for tu in &feed.trip_updates {
        if let Some(l) = line
            && let Some(route) = tu.route_id.as_deref()
            && !route_matches_line(route, l)
        {
            continue;
        }

        // Find the origin stop with a usable future time + its sequence.
        // #12981: a stop the feed marks SKIPPED is not served.
        // #12981: keep the origin's list position; it is the travel order
        // when the feed omits `stop_sequence`.
        let origin = tu.stops.iter().enumerate().find(|&(_, s)| {
            s.stop_id.as_deref() == Some(from.stop_id)
                && served(s)
                && s.departure
                    .or(s.arrival)
                    .map(|t| t >= now_epoch)
                    .unwrap_or(false)
        });
        let Some((origin_pos, origin)) = origin else {
            continue;
        };
        let Some((depart_epoch, depart_delay)) = stop_time(origin, true) else {
            continue;
        };

        // Optional downstream destination arrival (must come after origin).
        let arrive = match to {
            Some(dest) => {
                // #12981: a stop the train reached before the origin is no
                // destination, so an inbound trip never answers an outbound ask.
                let origin_at = (origin_pos, origin.stop_sequence);
                let dest_stop = tu.stops.iter().enumerate().find(|&(pos, s)| {
                    s.stop_id.as_deref() == Some(dest.stop_id)
                        && served(s)
                        && travels_after(origin_at, (pos, s.stop_sequence))
                });
                match dest_stop {
                    Some((_, d)) => stop_time(d, false).map(|t| (t, d.relationship)),
                    // Destination requested but this trip does not serve it.
                    None => continue,
                }
            }
            None => None,
        };

        departures.push(Departure {
            trip_id: tu.trip_id.clone(),
            route_id: tu.route_id.clone(),
            depart_epoch,
            depart_delay,
            depart_data: time_data(origin.relationship),
            track: origin.assigned_track.clone(),
            arrive_epoch: arrive.map(|((t, _), _)| t),
            arrive_delay: arrive.and_then(|((_, d), _)| d),
            arrive_data: arrive.map(|(_, rel)| time_data(rel)),
        });
    }

    departures.sort_by_key(|d| d.depart_epoch);
    departures.truncate(limit.max(1));

    let items: Vec<Value> = departures
        .iter()
        .map(|d| {
            json!({
                "trip_id": d.trip_id,
                "line": d.route_id.as_deref().map(route_name),
                "depart": format_eastern_hhmm(d.depart_epoch),
                "depart_epoch": d.depart_epoch,
                "depart_data": d.depart_data,
                "depart_delay_secs": d.depart_delay,
                "track": d.track,
                "arrive": d.arrive_epoch.and_then(format_eastern_hhmm),
                "arrive_epoch": d.arrive_epoch,
                "arrive_data": d.arrive_data,
                "arrive_delay_secs": d.arrive_delay,
            })
        })
        .collect();

    json!({
        "from": from.name,
        "to": to.map(|s| s.name),
        "line": line,
        "count": items.len(),
        "departures": items,
        "timezone": "America/New_York",
        "source": "MTA Metro-North GTFS-Realtime",
        // #12981: what the per-time markers mean.
        "time_data": TIME_DATA_LEGEND,
    })
}

/// True when the stop `later` comes strictly after the stop `earlier` in a
/// trip's travel order; each stop is `(list position, stop_sequence)`.
///
/// Why: #12981 — the live MNR feed omits `stop_sequence` on every stop, and
/// treating an absent sequence as "in order" paired an inbound trip's earlier
/// stop as the arrival of an outbound ask.
/// What: compares `stop_sequence` when both stops carry one; otherwise
/// compares list positions, since the feed lists stops in travel order.
/// Test: `an_inbound_trip_is_not_a_grand_central_to_stamford_departure`,
/// `an_outbound_trip_is_not_a_stamford_to_grand_central_departure`,
/// `a_destination_listed_before_the_origin_is_no_match_with_one_sequence_absent`.
fn travels_after(earlier: (usize, Option<u32>), later: (usize, Option<u32>)) -> bool {
    match (earlier.1, later.1) {
        (Some(e), Some(l)) => l > e,
        // #12981: an absent sequence falls back to list position, never `true`.
        _ => later.0 > earlier.0,
    }
}

/// Build the alerts result from a decoded feed (pure — no I/O).
///
/// Why: Alert filtering + shaping is testable without the network.
/// What: Maps each alert to `{ lines, header, description }`, applying the
/// optional line filter (an alert passes when ANY informed route matches, or
/// when it names no routes — system-wide alerts always surface).
/// Test: `build_alerts_filters_by_line`.
pub fn build_alerts(feed: &Feed, line: Option<&str>) -> Value {
    let items: Vec<Value> = feed
        .alerts
        .iter()
        .filter(|a| match line {
            Some(l) => {
                a.route_ids.is_empty() || a.route_ids.iter().any(|r| route_matches_line(r, l))
            }
            None => true,
        })
        .map(|a| {
            let lines: Vec<String> = a.route_ids.iter().map(|r| route_name(r)).collect();
            json!({
                "lines": lines,
                "header": a.header,
                "description": a.description,
            })
        })
        .collect();

    json!({
        "line": line,
        "count": items.len(),
        "alerts": items,
        "source": "MTA Metro-North GTFS-Realtime",
    })
}

/// Read an environment variable by name; the production key lookup.
fn env_lookup(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// Fetch the raw GTFS-RT feed bytes from `source`; a non-2xx status is
/// [`FeedError::Status`] (#12981). `lookup` reads the key variable by name
/// (#12981: a parameter so a test can supply a key without the process env).
async fn fetch_feed_bytes(
    client: &reqwest::Client,
    source: &FeedSource,
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Vec<u8>, FeedError> {
    let resp = feed_request(client, source, lookup).send().await?;
    let status = resp.status();
    if !status.is_success() {
        return Err(FeedError::Status(status));
    }
    Ok(resp.bytes().await?.to_vec())
}

/// `feed`, unless it is too empty to answer from.
///
/// Why: #12981 — a 200 with an empty body, or a dead feed, decodes to a feed
/// with no trip updates; answering from it would read as "no trains".
/// What: with `need_trips` (the schedule) a feed with no trip updates is
/// [`FeedError::NoTripUpdates`]; without it (the alerts) only a feed with no
/// trip updates and no alerts is.
/// Test: `an_empty_feed_is_a_feed_failure_not_an_empty_timetable`,
/// `a_feed_with_trains_but_no_match_is_not_a_feed_failure`.
fn checked_feed(feed: Feed, need_trips: bool) -> Result<Feed, FeedError> {
    if feed.trip_updates.is_empty() && (need_trips || feed.alerts.is_empty()) {
        return Err(FeedError::NoTripUpdates);
    }
    Ok(feed)
}

/// The [`checked_feed`] from `source` (`trips` as its `need_trips`), or the
/// error result a tool returns.
/// Test: `a_real_http_error_status_is_a_feed_failure_naming_it`,
/// `an_empty_feed_is_a_feed_failure_not_an_empty_timetable`.
async fn read_feed(
    client: &reqwest::Client,
    source: &FeedSource,
    trips: bool,
) -> Result<Feed, ToolResult> {
    let bytes = fetch_feed_bytes(client, source, env_lookup)
        .await
        .map_err(|e| feed_failure(&e))?;
    let feed = decode_feed(&bytes)
        .map_err(|e| ToolResult::err(format!("failed to decode Metro-North feed: {e}")))?;
    checked_feed(feed, trips).map_err(|e| feed_failure(&e))
}

/// True when `to` is `https` on the same host and port as `from` (#12981).
/// Test: `only_a_same_origin_https_redirect_is_followed`.
fn same_https_origin(from: &reqwest::Url, to: &reqwest::Url) -> bool {
    to.scheme() == "https"
        && to.host_str() == from.host_str()
        && to.port_or_known_default() == from.port_or_known_default()
}

/// The feed client: a 12 s timeout and a same-origin redirect policy.
///
/// Why: #12981 — reqwest keeps `x-api-key` across a redirect, so a hop to
/// another host or to `http` would carry the key there.
/// What: follows at most [`MAX_REDIRECTS`] hops, each to the same https
/// origin; any other redirect is not followed, and its 3xx status becomes
/// [`FeedError::Status`].
/// Test: `a_redirect_to_another_origin_is_not_followed_with_the_key`,
/// `only_a_same_origin_https_redirect_is_followed`.
fn build_http_client() -> reqwest::Client {
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        let follow = attempt.previous().len() <= MAX_REDIRECTS
            && attempt
                .previous()
                .last()
                .is_some_and(|from| same_https_origin(from, attempt.url()));
        if follow {
            attempt.follow()
        } else {
            attempt.stop()
        }
    });
    reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(redirects)
        .build()
        .unwrap_or_default()
}

/// The `get_train_schedule` tool.
pub struct GetTrainScheduleTool {
    client: reqwest::Client,
    source: FeedSource,
}

impl Default for GetTrainScheduleTool {
    fn default() -> Self {
        Self::new()
    }
}

impl GetTrainScheduleTool {
    pub fn new() -> Self {
        Self::with_source(FeedSource::from_env())
    }

    /// #12981: a tool reading `source`, as a skill's config names it.
    pub fn with_source(source: FeedSource) -> Self {
        Self {
            client: build_http_client(),
            source,
        }
    }

    /// The feed this tool reads.
    pub fn source(&self) -> &FeedSource {
        &self.source
    }

    /// Resolve raw args into a validated query (station names -> stations).
    fn parse_query(args: &Value) -> Result<ScheduleQuery, String> {
        let from_raw = args
            .get("from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing required argument `from` (origin station name)".to_string())?;
        let from = match_station(from_raw)
            .ok_or_else(|| format!("unknown origin station '{from_raw}'"))?;

        let to = match args.get("to").and_then(Value::as_str).map(str::trim) {
            Some(raw) if !raw.is_empty() => Some(
                match_station(raw).ok_or_else(|| format!("unknown destination station '{raw}'"))?,
            ),
            _ => None,
        };

        let line = args
            .get("line")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(3)
            .clamp(1, 10) as usize;

        Ok(ScheduleQuery {
            from,
            to,
            line,
            limit,
        })
    }
}

#[async_trait]
impl ToolExecutor for GetTrainScheduleTool {
    fn name(&self) -> &str {
        "get_train_schedule"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "get_train_schedule",
                "description": "Get upcoming real-time MTA Metro-North departures from a station, optionally toward a destination and/or on a specific line. Returns the next departures in Eastern time with assigned track (when posted) and downstream arrival time when a destination is given. Each time has a marker (depart_data / arrive_data): 'live' is a realtime time from the feed, 'scheduled' means the feed says it has no realtime data for that stop. A feed failure is an error, never an empty timetable. GTFS-Realtime data.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "from": { "type": "string", "description": "Origin station name, e.g. 'Grand Central', 'Stamford', 'White Plains'. Partial names accepted." },
                        "to": { "type": "string", "description": "Optional destination station name to filter to trains that serve it and report the arrival time." },
                        "line": { "type": "string", "description": "Optional line filter: Hudson, Harlem, New Haven, New Canaan, Danbury, or Waterbury." },
                        "limit": { "type": "integer", "description": "How many upcoming departures to return (1-10, default 3)." }
                    },
                    "required": ["from"],
                    "additionalProperties": false
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let query = match Self::parse_query(&args) {
            Ok(q) => q,
            Err(e) => return ToolResult::err(e),
        };
        // #12981: a feed with no trip updates is a feed failure, not "no trains".
        let feed = match read_feed(&self.client, &self.source, true).await {
            Ok(f) => f,
            Err(failure) => return failure,
        };
        let now = chrono::Utc::now().timestamp();
        let out = build_schedule(
            &feed,
            query.from,
            query.to,
            query.line.as_deref(),
            query.limit,
            now,
        );
        match serde_json::to_string(&out) {
            Ok(s) => ToolResult::ok(s),
            Err(e) => ToolResult::err(format!("failed to serialize schedule: {e}")),
        }
    }
}

/// The `get_train_alerts` tool.
pub struct GetTrainAlertsTool {
    client: reqwest::Client,
    source: FeedSource,
}

impl Default for GetTrainAlertsTool {
    fn default() -> Self {
        Self::new()
    }
}

impl GetTrainAlertsTool {
    pub fn new() -> Self {
        Self::with_source(FeedSource::from_env())
    }

    /// #12981: a tool reading `source`, as a skill's config names it.
    pub fn with_source(source: FeedSource) -> Self {
        Self {
            client: build_http_client(),
            source,
        }
    }

    /// The feed this tool reads.
    pub fn source(&self) -> &FeedSource {
        &self.source
    }
}

#[async_trait]
impl ToolExecutor for GetTrainAlertsTool {
    fn name(&self) -> &str {
        "get_train_alerts"
    }

    fn schema(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "get_train_alerts",
                "description": "Get active MTA Metro-North service alerts (delays, suspensions, advisories), optionally filtered to one line. System-wide alerts always surface. Keyless GTFS-Realtime data.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "line": { "type": "string", "description": "Optional line filter: Hudson, Harlem, New Haven, New Canaan, Danbury, or Waterbury." }
                    },
                    "additionalProperties": false
                }
            }
        })
    }

    async fn execute(&self, args: Value) -> ToolResult {
        let line = args
            .get("line")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        // #12981: an empty feed is a feed failure, not "no alerts".
        let feed = match read_feed(&self.client, &self.source, false).await {
            Ok(f) => f,
            Err(failure) => return failure,
        };
        let out = build_alerts(&feed, line.as_deref());
        match serde_json::to_string(&out) {
            Ok(s) => ToolResult::ok(s),
            Err(e) => ToolResult::err(format!("failed to serialize alerts: {e}")),
        }
    }
}

#[cfg(test)]
#[path = "metro_north_tests.rs"]
mod tests;
