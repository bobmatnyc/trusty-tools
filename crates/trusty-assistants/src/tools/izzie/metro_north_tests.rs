//! Tests for the Metro-North feed->output mappers.
//!
//! Why: `execute` fetches the live protobuf feed; the logic worth pinning is
//! departure selection, downstream-arrival matching, line filtering, sorting,
//! limiting, alert filtering, and Eastern-time formatting. All are pure and
//! tested here against hand-built `Feed` fixtures.
//! What: Constructs `Feed`/`TripUpdate`/`StopTimeUpdate`/`Alert` directly and
//! asserts on the shaped JSON, plus arg validation and an `#[ignore]` live
//! smoke test.
//! Test: This file IS the test module for `metro_north`.

use std::sync::{Arc, Mutex};

use super::super::gtfs_rt::{Alert, StopRelationship, StopTimeUpdate, TripUpdate};
use super::super::stations::match_station;
use super::*;

fn stop(
    id: &str,
    seq: u32,
    depart: Option<i64>,
    arrive: Option<i64>,
    track: Option<&str>,
) -> StopTimeUpdate {
    StopTimeUpdate {
        stop_id: Some(id.to_string()),
        stop_sequence: Some(seq),
        arrival: arrive,
        departure: depart,
        assigned_track: track.map(str::to_string),
        ..StopTimeUpdate::default()
    }
}

fn trip(id: &str, route: &str, stops: Vec<StopTimeUpdate>) -> TripUpdate {
    TripUpdate {
        trip_id: Some(id.to_string()),
        route_id: Some(route.to_string()),
        start_date: Some("20260722".to_string()),
        start_time: None,
        stops,
    }
}

#[test]
fn format_eastern_hhmm_known_epoch() {
    // 2026-07-22 18:42:00 UTC -> 14:42 EDT (UTC-4 in July).
    let s = format_eastern_hhmm(1_753_209_720).unwrap();
    assert_eq!(s, "14:42");
}

#[test]
fn build_schedule_orders_filters_and_limits() {
    let gct = match_station("Grand Central").unwrap(); // stop_id "1"
    let now = 1_000_000_000;
    let feed = Feed {
        trip_updates: vec![
            // New Haven (route 3) departs later.
            trip(
                "later",
                "3",
                vec![stop("1", 1, Some(now + 600), None, Some("24"))],
            ),
            // Hudson (route 1) departs sooner.
            trip(
                "sooner",
                "1",
                vec![stop("1", 1, Some(now + 120), None, None)],
            ),
            // A past departure -> excluded.
            trip("past", "2", vec![stop("1", 1, Some(now - 300), None, None)]),
            // Different origin -> excluded.
            trip(
                "other",
                "2",
                vec![stop("74", 1, Some(now + 60), None, None)],
            ),
        ],
        alerts: vec![],
    };

    // No line filter: soonest-first, both future trips, limit 5.
    let out = build_schedule(&feed, gct, None, None, 5, now);
    let deps = out["departures"].as_array().unwrap();
    assert_eq!(deps.len(), 2, "past + wrong-origin trips excluded");
    assert_eq!(deps[0]["trip_id"], "sooner");
    assert_eq!(deps[0]["line"], "Hudson");
    assert_eq!(deps[1]["trip_id"], "later");
    assert_eq!(deps[1]["line"], "New Haven");
    assert_eq!(deps[1]["track"], "24");

    // Limit truncates to the soonest.
    let limited = build_schedule(&feed, gct, None, None, 1, now);
    assert_eq!(limited["departures"].as_array().unwrap().len(), 1);
    assert_eq!(limited["departures"][0]["trip_id"], "sooner");

    // Line filter keeps only the New Haven trip.
    let nh = build_schedule(&feed, gct, None, Some("New Haven"), 5, now);
    let nh_deps = nh["departures"].as_array().unwrap();
    assert_eq!(nh_deps.len(), 1);
    assert_eq!(nh_deps[0]["trip_id"], "later");
}

#[test]
fn build_schedule_requires_downstream_destination() {
    let gct = match_station("Grand Central").unwrap(); // "1"
    let stamford = match_station("Stamford").unwrap(); // "124"
    let now = 1_000_000_000;
    let feed = Feed {
        trip_updates: vec![
            // Serves GCT then Stamford downstream -> included with arrival.
            trip(
                "to-stamford",
                "3",
                vec![
                    stop("1", 1, Some(now + 100), None, Some("30")),
                    stop("124", 8, None, Some(now + 3000), None),
                ],
            ),
            // Serves GCT but NOT Stamford -> excluded when `to` is set.
            trip(
                "to-nowhere",
                "1",
                vec![stop("1", 1, Some(now + 200), None, None)],
            ),
        ],
        alerts: vec![],
    };

    let out = build_schedule(&feed, gct, Some(stamford), None, 5, now);
    let deps = out["departures"].as_array().unwrap();
    assert_eq!(deps.len(), 1, "only the trip serving Stamford survives");
    assert_eq!(deps[0]["trip_id"], "to-stamford");
    assert_eq!(deps[0]["arrive_epoch"], now + 3000);
    assert!(deps[0]["arrive"].is_string());
    assert_eq!(out["to"], "Stamford");
}

/// A stop as the live MNR feed sends it (#12981): no `stop_sequence`, no
/// schedule relationship, arrival equal to departure.
fn unsequenced(id: &str, at: i64) -> StopTimeUpdate {
    StopTimeUpdate {
        stop_id: Some(id.to_string()),
        arrival: Some(at),
        departure: Some(at),
        ..StopTimeUpdate::default()
    }
}

/// One outbound trip (Grand Central then Stamford) and one inbound trip
/// (Stamford then Grand Central), every stop without `stop_sequence`. Both
/// Grand Central times and both Stamford times lie after `now`.
fn both_directions(now: i64) -> Feed {
    Feed {
        trip_updates: vec![
            trip(
                "outbound",
                "3",
                vec![unsequenced("1", now + 600), unsequenced("124", now + 3600)],
            ),
            trip(
                "inbound",
                "3",
                vec![unsequenced("124", now + 300), unsequenced("1", now + 3300)],
            ),
        ],
        alerts: vec![],
    }
}

/// The trip ids of `out`, asserting no departure arrives before it departs.
fn trip_ids_arriving_after_departure(out: &Value) -> Vec<String> {
    let deps = out["departures"].as_array().expect("departures");
    for d in deps {
        let (depart, arrive) = (d["depart_epoch"].as_i64(), d["arrive_epoch"].as_i64());
        assert!(arrive >= depart, "arrives before it departs: {d}");
    }
    deps.iter()
        .map(|d| d["trip_id"].as_str().expect("trip_id").to_string())
        .collect()
}

/// #12981: with `stop_sequence` absent, as on the live feed, an inbound trip
/// is not a Grand Central -> Stamford departure; only the outbound trip is.
#[test]
fn an_inbound_trip_is_not_a_grand_central_to_stamford_departure() {
    let gct = match_station("Grand Central").unwrap(); // "1"
    let stamford = match_station("Stamford").unwrap(); // "124"
    let now = 1_000_000_000;
    let out = build_schedule(&both_directions(now), gct, Some(stamford), None, 10, now);
    assert_eq!(trip_ids_arriving_after_departure(&out), vec!["outbound"]);
    assert_eq!(out["departures"][0]["arrive_epoch"], now + 3600);
}

/// #12981: the mirror ask, Stamford -> Grand Central, returns only the
/// inbound trip.
#[test]
fn an_outbound_trip_is_not_a_stamford_to_grand_central_departure() {
    let gct = match_station("Grand Central").unwrap(); // "1"
    let stamford = match_station("Stamford").unwrap(); // "124"
    let now = 1_000_000_000;
    let out = build_schedule(&both_directions(now), stamford, Some(gct), None, 10, now);
    assert_eq!(trip_ids_arriving_after_departure(&out), vec!["inbound"]);
    assert_eq!(out["departures"][0]["arrive_epoch"], now + 3300);
}

/// #12981: when `stop_sequence` is present on one of the two stops and absent
/// on the other, list position decides: a destination listed before the
/// origin is no match, one listed after it is.
#[test]
fn a_destination_listed_before_the_origin_is_no_match_with_one_sequence_absent() {
    let gct = match_station("Grand Central").unwrap(); // "1"
    let stamford = match_station("Stamford").unwrap(); // "124"
    let now = 1_000_000_000;
    let sequenced = |id: &str, seq: u32, at: i64| StopTimeUpdate {
        stop_sequence: Some(seq),
        ..unsequenced(id, at)
    };
    let feed = Feed {
        trip_updates: vec![
            // Origin sequenced, destination not, destination listed after.
            trip(
                "forward",
                "3",
                vec![sequenced("1", 1, now + 600), unsequenced("124", now + 3600)],
            ),
            // Origin sequenced, destination not, destination listed before.
            trip(
                "back-origin-sequenced",
                "3",
                vec![unsequenced("124", now + 200), sequenced("1", 9, now + 3200)],
            ),
            // Destination sequenced, origin not, destination listed before.
            trip(
                "back-destination-sequenced",
                "3",
                vec![sequenced("124", 2, now + 300), unsequenced("1", now + 3300)],
            ),
        ],
        alerts: vec![],
    };
    let out = build_schedule(&feed, gct, Some(stamford), None, 10, now);
    assert_eq!(trip_ids_arriving_after_departure(&out), vec!["forward"]);
}

#[test]
fn build_alerts_filters_by_line() {
    let feed = Feed {
        trip_updates: vec![],
        alerts: vec![
            Alert {
                route_ids: vec!["1".to_string()], // Hudson
                header: Some("Hudson delays".to_string()),
                description: Some("Signal problems".to_string()),
            },
            Alert {
                route_ids: vec!["3".to_string()], // New Haven
                header: Some("New Haven suspended".to_string()),
                description: None,
            },
            Alert {
                route_ids: vec![], // system-wide -> always surfaces
                header: Some("Holiday schedule".to_string()),
                description: None,
            },
        ],
    };

    let all = build_alerts(&feed, None);
    assert_eq!(all["count"], 3);

    let hudson = build_alerts(&feed, Some("Hudson"));
    let items = hudson["alerts"].as_array().unwrap();
    // Hudson-specific + the system-wide alert.
    assert_eq!(items.len(), 2);
    let headers: Vec<&str> = items
        .iter()
        .map(|a| a["header"].as_str().unwrap())
        .collect();
    assert!(headers.contains(&"Hudson delays"));
    assert!(headers.contains(&"Holiday schedule"));
    assert!(!headers.contains(&"New Haven suspended"));
    assert_eq!(items[0]["lines"][0], "Hudson");
}

#[test]
fn parse_query_validates_stations() {
    // Missing `from`.
    assert!(GetTrainScheduleTool::parse_query(&json!({})).is_err());
    // Unknown origin.
    assert!(GetTrainScheduleTool::parse_query(&json!({ "from": "Narnia" })).is_err());
    // Valid; limit clamps.
    let q = GetTrainScheduleTool::parse_query(&json!({
        "from": "Stamford", "to": "Grand Central", "line": "New Haven", "limit": 99
    }))
    .unwrap();
    assert_eq!(q.from.stop_id, "124");
    assert_eq!(q.to.unwrap().stop_id, "1");
    assert_eq!(q.line.as_deref(), Some("New Haven"));
    assert_eq!(q.limit, 10);
    // Unknown destination errors.
    assert!(
        GetTrainScheduleTool::parse_query(&json!({ "from": "Stamford", "to": "Narnia" })).is_err()
    );
}

#[test]
fn tools_report_their_names() {
    assert_eq!(GetTrainScheduleTool::new().name(), "get_train_schedule");
    assert_eq!(GetTrainAlertsTool::new().name(), "get_train_alerts");
}

/// #12981: each departure and arrival time carries a marker derived from the
/// feed: (a) a time with a delay is `live`, (b) a stop the feed flags
/// `NO_DATA` is `scheduled`, (c) a bare time is `live`. No case without a
/// `NO_DATA` flag reads `scheduled`. A SKIPPED stop is not served.
#[test]
fn each_time_carries_a_marker_true_to_the_feed() {
    let gct = match_station("Grand Central").unwrap(); // "1"
    let stamford = match_station("Stamford").unwrap(); // "124"
    let now = 1_000_000_000;
    let delayed = StopTimeUpdate {
        departure_delay: Some(180),
        ..stop("1", 1, Some(now + 100), None, None)
    };
    let no_data_arrival = StopTimeUpdate {
        relationship: Some(StopRelationship::NoData),
        ..stop("124", 8, None, Some(now + 3000), None)
    };
    let bare_arrival = stop("124", 8, None, Some(now + 3200), None);
    let no_data_origin = StopTimeUpdate {
        relationship: Some(StopRelationship::NoData),
        ..stop("1", 1, Some(now + 300), None, None)
    };
    let skipped_origin = StopTimeUpdate {
        relationship: Some(StopRelationship::Skipped),
        ..stop("1", 1, Some(now + 50), None, None)
    };
    let feed = Feed {
        trip_updates: vec![
            trip("a-delay", "3", vec![delayed, no_data_arrival]),
            trip(
                "c-bare",
                "3",
                vec![stop("1", 1, Some(now + 200), None, None), bare_arrival],
            ),
            trip(
                "b-no-data",
                "3",
                vec![no_data_origin, stop("124", 8, None, Some(now + 3400), None)],
            ),
            trip(
                "skipped",
                "3",
                vec![skipped_origin, stop("124", 8, None, Some(now + 2000), None)],
            ),
        ],
        alerts: vec![],
    };

    let out = build_schedule(&feed, gct, Some(stamford), None, 10, now);
    let deps = out["departures"].as_array().unwrap();
    let ids: Vec<&str> = deps
        .iter()
        .map(|d| d["trip_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec!["a-delay", "c-bare", "b-no-data"],
        "skipped stop not served"
    );
    // (a) delay present -> live, with the delay.
    assert_eq!(deps[0]["depart_data"], "live");
    assert_eq!(deps[0]["depart_delay_secs"], 180);
    assert_eq!(deps[0]["arrive_data"], "scheduled", "NO_DATA arrival");
    // (c) a time and nothing else -> live, no delay.
    assert_eq!(deps[1]["depart_data"], "live");
    assert!(deps[1]["depart_delay_secs"].is_null());
    assert_eq!(deps[1]["arrive_data"], "live");
    // (b) NO_DATA origin -> scheduled.
    assert_eq!(deps[2]["depart_data"], "scheduled");
    assert_eq!(deps[2]["arrive_data"], "live");
    assert!(
        out["time_data"]
            .as_str()
            .unwrap()
            .contains("no realtime data")
    );

    assert_eq!(time_data(None), "live");
    assert_eq!(time_data(Some(StopRelationship::Scheduled)), "live");
    assert_eq!(time_data(Some(StopRelationship::Unscheduled)), "live");
    assert_eq!(time_data(Some(StopRelationship::Other(9))), "live");
    assert_eq!(time_data(Some(StopRelationship::NoData)), "scheduled");
}

/// #12981: the configured URL and the configured key-variable NAME reach the
/// request; the key is read by that name only, and a blank key sends no header.
#[test]
fn feed_request_uses_the_configured_url_and_key_variable() {
    let source = FeedSource {
        url: "https://feed.example.test/mnr.pb".to_string(),
        api_key_env: Some("TA_TEST_MNR_KEY".to_string()),
    };
    let client = reqwest::Client::new();
    let asked = std::sync::Mutex::new(Vec::new());
    let req = feed_request(&client, &source, |name| {
        asked.lock().unwrap().push(name.to_string());
        Some("k-123".to_string())
    })
    .build()
    .unwrap();
    assert_eq!(req.url().as_str(), "https://feed.example.test/mnr.pb");
    assert_eq!(
        req.headers().get("x-api-key").unwrap().to_str().unwrap(),
        "k-123"
    );
    assert_eq!(*asked.lock().unwrap(), vec!["TA_TEST_MNR_KEY".to_string()]);

    let blank = feed_request(&client, &source, |_| Some("  ".to_string()))
        .build()
        .unwrap();
    assert!(blank.headers().get("x-api-key").is_none());
    let unnamed = FeedSource {
        api_key_env: None,
        ..source
    };
    let none = feed_request(&client, &unnamed, |_| Some("k".to_string()))
        .build()
        .unwrap();
    assert!(none.headers().get("x-api-key").is_none());
}

/// #12679: the default feed is the `mtagtfsfeeds` path, and the request
/// carries it unchanged: `%2F` is neither decoded to `/` nor re-encoded.
#[test]
fn default_feed_url_is_the_mtagtfsfeeds_path_sent_as_written() {
    let expected = "https://api-endpoint.mta.info/Dataservice/mtagtfsfeeds/mnr%2Fgtfs-mnr";
    assert_eq!(DEFAULT_FEED_URL, expected);
    let source = FeedSource {
        url: DEFAULT_FEED_URL.to_string(),
        api_key_env: None,
    };
    let req = feed_request(&reqwest::Client::new(), &source, |_| None)
        .build()
        .unwrap();
    assert_eq!(req.url().as_str(), expected);
    assert_eq!(req.url().path(), "/Dataservice/mtagtfsfeeds/mnr%2Fgtfs-mnr");
}

/// #12981: an HTTP 403 is a feed failure naming the status, not "no trains".
#[test]
fn a_forbidden_feed_is_reported_as_a_feed_failure() {
    let result = feed_failure(&FeedError::Status(reqwest::StatusCode::FORBIDDEN));
    assert!(result.is_error());
    let text = result.content();
    assert!(text.contains("feed failed"), "{text}");
    assert!(text.contains("403 Forbidden"), "{text}");
    assert!(text.contains("not an empty timetable"), "{text}");
    assert!(!text.contains("\"departures\""), "{text}");
}

/// Serve `app` on a loopback port; returns `http://127.0.0.1:<port>`.
async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    format!("http://{addr}")
}

/// #12981: only an https redirect to the same host and port is followed.
#[test]
fn only_a_same_origin_https_redirect_is_followed() {
    let url = |s: &str| reqwest::Url::parse(s).expect("url");
    let from = url("https://api-endpoint.mta.info/feed");
    assert!(same_https_origin(
        &from,
        &url("https://api-endpoint.mta.info/moved")
    ));
    for to in [
        "http://api-endpoint.mta.info/moved",
        "https://feeds.example.com/moved",
        "https://api-endpoint.mta.info:8443/moved",
        "https://127.0.0.1/moved",
    ] {
        assert!(!same_https_origin(&from, &url(to)), "{to}");
    }
}

/// #12981: the first hop answers 302 to a second listener on another origin.
/// The fetch stops at the 302 and names it, and the second listener never
/// receives the key.
#[tokio::test]
async fn a_redirect_to_another_origin_is_not_followed_with_the_key() {
    use axum::Router;
    use axum::http::header::LOCATION;
    use axum::http::{HeaderMap, StatusCode};
    let keys: Arc<Mutex<Vec<Option<String>>>> = Arc::default();
    let log = Arc::clone(&keys);
    let second_app = Router::new().fallback(move |headers: HeaderMap| {
        let log = Arc::clone(&log);
        async move {
            let key = headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            log.lock().expect("log").push(key);
            StatusCode::OK
        }
    });
    let second = serve(second_app).await;
    let target = format!("{second}/feed");
    let first_app = Router::new().fallback(move || {
        let target = target.clone();
        async move { (StatusCode::FOUND, [(LOCATION, target)]) }
    });
    let first = serve(first_app).await;
    let source = FeedSource {
        url: format!("{first}/feed"),
        api_key_env: Some("TA_TEST_MNR_KEY".to_string()),
    };
    let lookup = |_: &str| Some("secret-key".to_string());

    let result = fetch_feed_bytes(&build_http_client(), &source, lookup).await;

    assert!(
        matches!(result, Err(FeedError::Status(s)) if s == reqwest::StatusCode::FOUND),
        "{result:?}"
    );
    let failure = feed_failure(&result.expect_err("302"));
    assert!(
        failure.content().contains("HTTP 302"),
        "{}",
        failure.content()
    );
    let seen = keys.lock().expect("log");
    assert!(seen.iter().all(Option::is_none), "{seen:?}");
}

/// Answer every request with `status` and an empty body; returns the feed URL.
async fn status_stub(status: u16) -> String {
    use axum::http::StatusCode;
    let status = StatusCode::from_u16(status).expect("status");
    let app = axum::Router::new().fallback(move || async move { status });
    let base = serve(app).await;
    format!("{base}/feed")
}

/// The source for a loopback feed `url`, with no key variable.
fn loopback(url: &str) -> FeedSource {
    FeedSource {
        url: url.to_string(),
        api_key_env: None,
    }
}

/// #12981: a real HTTP 403 and a real HTTP 500, each with an empty body, are
/// feed failures naming the status from both tools, never an empty answer.
#[tokio::test]
async fn a_real_http_error_status_is_a_feed_failure_naming_it() {
    for (status, named) in [
        (403, "HTTP 403 Forbidden"),
        (500, "HTTP 500 Internal Server Error"),
    ] {
        let url = status_stub(status).await;
        let schedule = GetTrainScheduleTool::with_source(loopback(&url))
            .execute(json!({ "from": "Grand Central" }))
            .await;
        let alerts = GetTrainAlertsTool::with_source(loopback(&url))
            .execute(json!({}))
            .await;
        for result in [schedule, alerts] {
            let text = result.content();
            assert!(result.is_error(), "{status}: {text}");
            assert!(text.contains(named), "{status}: {text}");
            assert!(text.contains("not an empty timetable"), "{status}: {text}");
        }
    }
}

/// #12981: a 200 with an empty body decodes to a feed with no trip updates;
/// both tools answer a feed failure, never an empty timetable or no alerts.
#[tokio::test]
async fn an_empty_feed_is_a_feed_failure_not_an_empty_timetable() {
    let url = status_stub(200).await;
    let schedule = GetTrainScheduleTool::with_source(loopback(&url))
        .execute(json!({ "from": "Grand Central", "to": "Stamford" }))
        .await;
    let alerts = GetTrainAlertsTool::with_source(loopback(&url))
        .execute(json!({}))
        .await;
    for result in [schedule, alerts] {
        let text = result.content();
        assert!(result.is_error(), "{text}");
        assert!(text.contains("no trip updates"), "{text}");
        assert!(text.contains("not an empty timetable"), "{text}");
        assert!(!text.contains("\"departures\""), "{text}");
        assert!(!text.contains("\"alerts\""), "{text}");
    }
}

/// #12981: a feed with trains, none between the asked stations, is an empty
/// answer and not a feed failure; only a feed with no trip updates is one.
#[test]
fn a_feed_with_trains_but_no_match_is_not_a_feed_failure() {
    let gct = match_station("Grand Central").unwrap(); // "1"
    let stamford = match_station("Stamford").unwrap(); // "124"
    let now = 1_000_000_000;
    // A Hudson trip that never reaches Stamford.
    let hudson = trip("h1", "1", vec![stop("1", 1, Some(now + 100), None, None)]);
    let feed = Feed {
        trip_updates: vec![hudson],
        alerts: vec![],
    };
    let checked = checked_feed(feed, true).expect("a feed with trains");
    let out = build_schedule(&checked, gct, Some(stamford), None, 3, now);
    assert_eq!(out["count"], 0);

    let empty = checked_feed(Feed::default(), true);
    assert!(matches!(empty, Err(FeedError::NoTripUpdates)), "{empty:?}");
    let alerts_only = Feed {
        trip_updates: vec![],
        alerts: vec![Alert::default()],
    };
    assert!(checked_feed(alerts_only.clone(), false).is_ok());
    let strict = checked_feed(alerts_only, true);
    assert!(matches!(strict, Err(FeedError::NoTripUpdates)));
    let bare = checked_feed(Feed::default(), false);
    assert!(matches!(bare, Err(FeedError::NoTripUpdates)));
}

/// Live smoke test against the MTA feed — gated `#[ignore]` (network).
#[tokio::test]
#[ignore = "hits the live MTA Metro-North GTFS-RT feed; run manually with --ignored"]
async fn live_alerts_smoke() {
    let tool = GetTrainAlertsTool::new();
    let result = tool.execute(json!({})).await;
    assert!(!result.is_error(), "live alerts call failed: {result:?}");
    let parsed: serde_json::Value = serde_json::from_str(result.content()).unwrap();
    assert!(parsed["alerts"].is_array());
}
