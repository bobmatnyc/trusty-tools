//! `GET /api/architect/events` through the console (#13508).
//!
//! Why: the page drops its 2 s poll while the stream is open, so a stream
//! that stays silent, hangs the shutdown or outlives its client is worse
//! than none.
//! What: the production mount over a temp store, on a real loopback socket
//! where the connection matters and through `oneshot` where the body does.

#![cfg(feature = "architect-dashboard")]

// #14582: own HOME and PATH, set before any test runs.
#[path = "support/isolation.rs"]
mod isolation;

#[path = "support/architect_events.rs"]
mod support;

use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use support::{Client, EVENTS, LIMIT, Rig};
use tower::ServiceExt;

/// Replaces `<dir>/<id>.json` as the store's writers do: temp file, rename.
fn write_doc(dir: &Path, id: &str, version: u64) {
    let tmp = dir.join(format!(".{id}.tmp"));
    let doc = format!(r#"{{"version": {version}, "status": "open", "title": "synthetic"}}"#);
    std::fs::write(&tmp, doc).expect("write");
    std::fs::rename(&tmp, dir.join(format!("{id}.json"))).expect("rename");
}

/// The bound on the built console's start and on its exit.
#[cfg(unix)]
const SERVE_LIMIT: Duration = Duration::from_secs(30);

fn get(host: &str, path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header("host", host)
        .body(Body::empty())
        .expect("request")
}

async fn open(app: &Router, host: &str) -> Body {
    let resp = app
        .clone()
        .oneshot(get(host, EVENTS))
        .await
        .expect("router response");
    assert_eq!(resp.status(), StatusCode::OK);
    let mut body = resp.into_body();
    assert_eq!(frame(&mut body).await, "retry: 3000\n: open\n\n");
    body
}

/// The body's next frame.
async fn frame(body: &mut Body) -> String {
    let frame = body.frame().await.expect("a frame").expect("no error");
    let data = frame.into_data().expect("a data frame");
    String::from_utf8_lossy(&data).into_owned()
}

/// Item 1 and 2, and the 404 this replaces: the head, the opening frames,
/// and a write by another hand (the file, not the API) within a second. The
/// read the page makes for the event then returns that write, not the list
/// memo's older answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_write_reaches_the_page_within_a_second() {
    let rig = Rig::new().await.serve();
    let items = rig.store.join("items");
    let past = SystemTime::now() - Duration::from_secs(60);
    std::fs::File::open(&items)
        .and_then(|f| f.set_modified(past))
        .expect("backdate, so the list is memoised");
    let mut client = rig.client().await;
    let head = client.seen.to_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(
        head.contains("content-type: text/event-stream; charset=utf-8"),
        "{head}"
    );
    assert!(head.contains("cache-control: no-store"), "{head}");
    assert!(head.contains("x-accel-buffering: no"), "{head}");
    assert!(!head.contains("content-encoding"), "{head}");
    let item = "/api/architect/items?view=decisions";
    let mut memo = Client::send(&rig.host, item).await;
    assert!(memo.until("\"D01\"").await, "{}", memo.seen);

    let written = Instant::now();
    write_doc(&items, "D01", 41);
    assert!(
        client
            .until("data: {\"coll\":\"items\",\"id\":\"D01\",\"version\":41}\n\n")
            .await,
        "{}",
        client.seen
    );
    let took = written.elapsed();
    assert!(took < Duration::from_secs(1), "the event took {took:?}");

    let mut read = Client::send(&rig.host, item).await;
    assert!(read.until("synthetic").await, "a stale list: {}", read.seen);
}

/// The page under `/tools/architect/` reaches the same stream.
#[tokio::test]
async fn the_ui_prefix_serves_the_stream_too() {
    let rig = Rig::new().await;
    let req = get(&rig.host, "/tools/architect/api/events");
    let resp = rig.app.clone().oneshot(req).await.expect("response");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(rig.dash.event_clients(), 1);
}

/// The paused clock jumps over the silence, so the 15 s cost nothing.
#[tokio::test(start_paused = true)]
async fn silence_carries_a_heartbeat() {
    let rig = Rig::new().await;
    let mut body = open(&rig.app, &rig.host).await;
    for _ in 0..3 {
        let quiet = tokio::time::Instant::now();
        assert_eq!(frame(&mut body).await, ": hb\n\n");
        let quiet = quiet.elapsed();
        assert!(
            (Duration::from_secs(15)..Duration::from_secs(16)).contains(&quiet),
            "a heartbeat after {quiet:?}"
        );
    }
}

/// The frame that stands for whatever a full queue dropped.
const RESYNC: &str = "data: {\"coll\":\"*\",\"id\":\"\",\"version\":0}\n\n";
/// The events a client's queue holds: `QUEUE_MAX` in trusty-architect.
const QUEUE: usize = 256;

/// Adds the collection `burst`, documents `B000` on, in one rename, so one
/// scan reports them all. Returns the last id, quoted as a frame carries it.
fn burst(store: &Path, count: usize) -> String {
    let staged = store.join(".burst");
    std::fs::create_dir(&staged).expect("mkdir");
    for n in 0..count {
        write_doc(&staged, &format!("B{n:03}"), 1);
    }
    std::fs::rename(&staged, store.join("burst")).expect("rename");
    format!("\"B{:03}\"", count - 1)
}

/// Reads to the burst's `last` event or a resync, and returns that frame.
async fn last_or_resync(body: &mut Body, last: &str) -> String {
    loop {
        let next = frame(body).await;
        if next == RESYNC || next.contains(last) {
            return next;
        }
    }
}

/// Waits until `live` has heard every write; returns the frame that ended
/// the burst for it.
///
/// Why: a resync can replace the burst's last event, and nothing follows it
/// (#14273). A resync can also come early, so it proves nothing by itself.
/// What: after `last` or a resync, writes one more document and waits for
/// its own event. That event cannot be dropped: a burst under two queues long
/// leaves less than a queue behind its one resync.
/// Test: `a_resync_in_place_of_the_last_event_does_not_end_the_wait`.
async fn hears_every_write(live: &mut Body, store: &Path, last: &str) -> String {
    let heard = async {
        let end = last_or_resync(live, last).await;
        write_doc(&store.join("burst"), "AFTER", 1);
        while !frame(live).await.contains("\"AFTER\"") {}
        end
    };
    tokio::time::timeout(LIMIT, heard)
        .await
        .expect("the live client hears the last write")
}

/// Item 3: a body nobody reads finds one resync, and the other client had
/// every event's effect meanwhile.
#[tokio::test]
async fn an_unread_stream_gets_one_resync_and_holds_up_no_one() {
    let rig = Rig::new().await;
    let mut stalled = open(&rig.app, &rig.host).await;
    let mut live = open(&rig.app, &rig.host).await;
    // More than a queue holds, in one scan.
    let last = burst(&rig.store, 300);
    hears_every_write(&mut live, &rig.store, &last).await;
    assert_eq!(frame(&mut stalled).await, RESYNC);
}

/// #14273: the interleaving that hung the test above, forced. The live
/// client reads nothing until the whole burst is published, so its queue is
/// full when the last event comes and a resync takes that event's place.
#[tokio::test]
async fn a_resync_in_place_of_the_last_event_does_not_end_the_wait() {
    let rig = Rig::new().await;
    let mut live = open(&rig.app, &rig.host).await;
    // Subscribed second, so an event it has read is already in `live`'s
    // queue. Only the last event can overflow it, so its resync is that too.
    let mut observer = open(&rig.app, &rig.host).await;
    let last = burst(&rig.store, QUEUE + 1);
    tokio::time::timeout(LIMIT, last_or_resync(&mut observer, &last))
        .await
        .expect("the burst is published");
    let end = hears_every_write(&mut live, &rig.store, &last).await;
    assert_eq!(end, RESYNC, "the last event was not replaced");
}

/// Item 4: the server drops the subscription when the client goes, long
/// before a heartbeat could fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_leaves_releases_its_subscription() {
    let rig = Rig::new().await.serve();
    let (first, second) = (rig.client().await, rig.client().await);
    rig.clients(2).await;
    drop(first);
    rig.clients(1).await;
    drop(second);
    rig.clients(0).await;
}

/// Item 4: graceful shutdown waits for open responses, so it must end them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_open_stream_does_not_delay_shutdown() {
    let rig = Rig::new().await.serve();
    let mut client = rig.client().await;
    rig.stop.send(true).expect("the server runs");
    tokio::time::timeout(Duration::from_secs(5), rig.task)
        .await
        .expect("the open stream held the shutdown")
        .expect("server task")
        .expect("server");
    assert!(!client.until("never sent").await, "the stream ended");
    assert_eq!(rig.dash.event_clients(), 0);
}

/// The child, killed when a failed assertion leaves it running.
#[cfg(unix)]
struct Console(std::process::Child);

#[cfg(unix)]
impl Drop for Console {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Item 4 on the production path: the built `trusty-console serve`, stopped
/// as launchd stops it. Were `run_serve` to pass its listeners the plain
/// signal, the stream would be cut at the drain bound without its last
/// chunk. The discovery file's removal is the work that follows serving.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_served_console_ends_its_streams_at_sigterm() {
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().expect("tempdir");
    let checkout = support::checkout(dir.path());
    let (home, data) = (dir.path().join("home"), dir.path().join("data"));
    let bin = dir.path().join("bin");
    for d in [&home, &data, &bin] {
        std::fs::create_dir(d).expect("mkdir");
    }
    // Only temp paths and an empty PATH: no host config, no service started.
    let child = Command::new(env!("CARGO_BIN_EXE_trusty-console"))
        .args(["serve", "--http", "127.0.0.1:0"])
        .env_clear()
        .env("HOME", &home)
        .env("PATH", &bin)
        .env("TRUSTY_DATA_DIR_OVERRIDE", &data)
        .env("TRUSTY_MPM_ROOT", dir.path().join("mpm"))
        .env("DASHBOARD_ROOT", checkout.join("store"))
        .env("ARCHITECT_PROJECT_DIR", &checkout)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the console");
    let mut console = Console(child);

    let recorded = data.join("trusty-console/http_addr");
    let end = Instant::now() + SERVE_LIMIT;
    let addr = loop {
        let text = std::fs::read_to_string(&recorded).unwrap_or_default();
        if let Ok(addr) = text.trim().parse::<std::net::SocketAddr>() {
            break addr;
        }
        let exited = console.0.try_wait().expect("child status");
        assert!(exited.is_none(), "the console ended early: {exited:?}");
        assert!(Instant::now() < end, "the console never served");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    let mut client = Client::send(&addr.to_string(), EVENTS).await;
    assert!(client.until(": open\n\n").await, "{}", client.seen);

    let sent = Command::new("kill")
        .args(["-TERM", &console.0.id().to_string()])
        .status()
        .expect("run kill");
    assert!(sent.success());
    assert!(
        client.until("\r\n0\r\n\r\n").await,
        "cut off without the last chunk: {}",
        client.seen
    );
    let end = Instant::now() + SERVE_LIMIT;
    let status = loop {
        if let Some(status) = console.0.try_wait().expect("child status") {
            break status;
        }
        assert!(Instant::now() < end, "the console never exited");
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(status.success(), "{status}");
    assert!(!recorded.exists(), "the discovery file was left behind");
}

/// Item 6: the neighbours' guards cover the stream, and a refused request
/// subscribes nobody.
#[tokio::test]
async fn an_unauthorised_request_is_refused() {
    let rig = Rig::new().await;
    let foreign_origin = Request::builder()
        .uri(EVENTS)
        .header("host", &rig.host)
        .header("origin", "http://evil.example")
        .body(Body::empty())
        .expect("request");
    for (what, app, req) in [
        ("no gated listener", &rig.ungated, get(&rig.host, EVENTS)),
        ("a foreign Host", &rig.app, get("evil.example", EVENTS)),
        ("a foreign Origin", &rig.app, foreign_origin),
    ] {
        let resp = app.clone().oneshot(req).await.expect("response");
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{what}");
        assert_eq!(rig.dash.event_clients(), 0, "{what}");
    }
}

/// Item 7: a store that breaks under an open stream ends it, and one that is
/// broken refuses it. Neither is an open stream that reports nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_broken_store_ends_and_refuses_the_stream() {
    let rig = Rig::new().await.serve();
    let mut client = rig.client().await;
    std::fs::write(rig.store.join("items/bad.json"), "{\"version\":").expect("write");
    assert!(!client.until("never sent").await, "the stream ended");
    let mut refused = Client::send(&rig.host, EVENTS).await;
    assert!(
        refused.until("could not be scanned").await,
        "{}",
        refused.seen
    );
    assert!(refused.seen.starts_with("HTTP/1.1 503"), "{}", refused.seen);
}
