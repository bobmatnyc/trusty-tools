//! Live check of drags and scrolls while Notification Center shows something (#13511).
//!
//! Why: a banner and the open panel draw into a display-sized window of
//! Notification Center, so only macOS's answer tells what takes a mouse event
//! there. No fake can show that answer.
//! What: an in-process broker on the real launcher, window list, display list,
//! mouse-event query and notification wait drives the SignedCheck fixture
//! through `agent.sock`. Every gate decision is the broker's own; this file
//! only picks points and reads the audit log and the fixture's log. Steps:
//! `f` a drag under another app's window; `a` who takes a mouse event over and
//! beside a banner; `d` a drag into the banner; `b` as `a` for the open panel;
//! `e` a drag into the panel; `g` a wheel scroll and `c` a drag beside the
//! panel. Each prints `LIVE13511 <step> <verdict> <detail>`; missing evidence
//! is `NOT VERIFIED`, never `PASS`. The test fails when a step is not `PASS`.
//! It asks for help on stdout: `LIVE13511 NEED banner` (post one
//! notification) and `LIVE13511 NEED panel` (open Notification Center, leave it open).
//! A step cannot see what is on the screen: a person confirms the panel.
//! [`live_hit_tester_names_windows`] is read-only: run it as a launchd job to
//! show the query works from there, as the installed broker needs.
//! Run: `TRUSTY_SANDBOX=1 cargo test -p trusty-computer --test live_notification -- --ignored --exact live_drag_and_scroll_beside_notification_center --nocapture`.
//! Test: this file.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::dialog::FakeDialog;
use common::live::{Live, wait_for};
use common::rig::{Conn, consent};
use serde_json::{Value, json};
use trusty_computer::broker::{Broker, wall_clock};
use trusty_computer::broker_server::BrokerServer;
use trusty_computer::hit_test::{self, HitTester, Point, SystemHitTester};
use trusty_computer::host::{Display, HostProbe, SystemHost};
use trusty_computer::launcher::CuaAppLauncher;
use trusty_computer::pointer::{DRAG_TOOL, GRANT_FLAG, SCROLL_AT_TOOL};
use trusty_computer::supervisor::Supervisor;
use trusty_computer::window_mgmt::{self, FOCUS_TOOL, MOVE_TOOL};
use trusty_computer::window_order::{
    self, NOTIFICATION, REFUSAL, SystemWindowLister, WindowLister, WindowRecord,
};

const FIXTURE_BUNDLE: &str = "com.trusty.spike.signedcheck";
const PASS: &str = "PASS";
const FAIL: &str = "FAIL";
const OPEN: &str = "NOT VERIFIED";

type Verdict = (&'static str, String);

fn listed(wid: u64) -> Option<WindowRecord> {
    let list = SystemWindowLister.on_screen().ok()?;
    list.into_iter().find(|w| w.window_id == wid)
}

fn main_display() -> Display {
    let displays = SystemHost.displays().expect("displays");
    displays.into_iter().find(|d| d.main).expect("main display")
}

/// Is Notification Center's display-sized window, which the broker's window order skips, up now?
fn overlay_up(granted: &WindowRecord) -> bool {
    let displays = SystemHost.displays().unwrap_or_default();
    SystemWindowLister.on_screen().is_ok_and(|list| {
        list.iter().any(|w| {
            w.layer > 0
                && window_order::is_display_overlay(&SystemWindowLister, &displays, granted, w)
        })
    })
}

/// macOS's answer over a grid on the granted window, by receiver.
#[derive(Debug, Default)]
struct Reading {
    notification: Vec<Point>,
    granted: usize,
    other: Vec<u64>,
}

impl Reading {
    /// Notification Center takes some points and the granted window the others.
    fn proves(&self) -> bool {
        !self.notification.is_empty() && self.granted > 0
    }

    fn text(&self) -> String {
        format!(
            "Notification Center at {} points (first {:?}), the app at {}, others {:?}",
            self.notification.len(),
            self.notification.first(),
            self.granted,
            self.other
        )
    }
}

fn read_grid(wid: u64) -> Result<Reading, String> {
    let w = listed(wid).ok_or("the granted window is not listed")?;
    let points = hit_test::over(&w, &SystemHost.displays()?).map_err(|(_, e)| e)?;
    let hits = SystemHitTester::default().windows_at(&points)?;
    let windows = SystemWindowLister.on_screen()?;
    let mut out = Reading::default();
    for (point, hit) in points.iter().zip(hits) {
        let owner = windows.iter().find(|w| w.window_id == hit);
        if hit == wid {
            out.granted += 1;
        } else if owner.is_some_and(|w| window_order::is_notification(&SystemWindowLister, w)) {
            out.notification.push(*point);
        } else {
            out.other.push(hit);
        }
    }
    Ok(out)
}

/// The first reading that [`Reading::proves`], within `secs`; else the last one.
fn poll_grid(wid: u64, secs: u64) -> Result<Reading, String> {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        let got = read_grid(wid);
        if got.as_ref().is_ok_and(Reading::proves) || Instant::now() >= end {
            return got;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Still Notification Center at `point`, by a fresh query.
fn notification_at(point: Point) -> bool {
    let hit = SystemHitTester::default().windows_at(&[point]);
    let windows = SystemWindowLister.on_screen().unwrap_or_default();
    hit.is_ok_and(|h| {
        windows.iter().any(|w| {
            Some(&w.window_id) == h.first() && window_order::is_notification(&SystemWindowLister, w)
        })
    })
}

/// One agent session on the broker, and what it left behind.
struct Session {
    conn: Conn,
    grant: String,
    pid: u64,
    wid: u64,
    audit: PathBuf,
    log: PathBuf,
    /// Capture pixels per point.
    scale: f64,
}

/// The audit of one call: refusal codes in order, and the forward records.
struct Trail {
    refused: Vec<String>,
    forwards: Vec<Value>,
}

impl Session {
    fn call(&mut self, rid: &str, tool: &str, extra: Value) -> Value {
        let mut args = json!({"pid": self.pid, "window_id": self.wid});
        for (k, v) in extra.as_object().expect("object") {
            args[k] = v.clone();
        }
        let reply = self.conn.send(&json!({"op": "call", "grant_id": self.grant,
            "request_id": rid, "tool": tool, "args": args}));
        println!("{rid} {tool} {args}: {reply}");
        reply
    }

    fn trail(&self, rid: &str) -> Trail {
        let text = std::fs::read_to_string(&self.audit).expect("audit log");
        let mine: Vec<Value> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(|r| r["request_id"] == rid)
            .collect();
        Trail {
            refused: mine
                .iter()
                .filter_map(|r| r["refused"].as_str().map(str::to_owned))
                .collect(),
            forwards: mine
                .into_iter()
                .filter(|r| r["phase"] == "forward")
                .collect(),
        }
    }

    /// Input the fixture has received so far (`click`, `drag` and `scroll` lines).
    fn inputs(&self) -> Vec<String> {
        inputs(&self.log)
    }

    /// Wait up to `secs` for a new `kind` line after `before`.
    fn landed(&self, kind: &str, before: &[String], secs: u64) -> bool {
        let end = Instant::now() + Duration::from_secs(secs);
        loop {
            let now = self.inputs();
            if now.iter().skip(before.len()).any(|l| l.starts_with(kind)) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// A window-local capture point from points right of the left edge and up from the bottom one.
    fn above_bottom(&self, w: &WindowRecord, x: f64, up: f64) -> Point {
        (x * self.scale, (w.height - up) * self.scale)
    }

    /// A drag from the fixture's drag pad to the window-local `to`.
    fn drag(&mut self, rid: &str, w: &WindowRecord, to: Point) -> Value {
        let from = self.above_bottom(w, 30.0, 30.0);
        self.call(
            rid,
            DRAG_TOOL,
            json!({"from_x": from.0, "from_y": from.1, "to_x": to.0, "to_y": to.1}),
        )
    }

    /// The window-local capture point of the desktop point `p`.
    fn window_point(&self, w: &WindowRecord, p: Point) -> Point {
        ((p.0 - w.x) * self.scale, (p.1 - w.y) * self.scale)
    }

    fn move_to(&mut self, rid: &str, x: f64, y: f64) -> WindowRecord {
        let reply = self.call(rid, MOVE_TOOL, json!({"x": x, "y": y}));
        assert_eq!(reply["ok"], true, "move to ({x}, {y}): {reply}");
        let wid = self.wid;
        wait_for("the moved window", 5, || {
            listed(wid).filter(|w| (w.x - x).abs() <= 2.0 && (w.y - y).abs() <= 2.0)
        })
    }
}

fn inputs(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|l| {
            ["click ", "drag ", "scroll "]
                .iter()
                .any(|k| l.starts_with(k))
        })
        .map(str::to_owned)
        .collect()
}

/// A drag refused without the driver and without any input at the fixture.
fn untouched(s: &Session, rid: &str, before: &[String]) -> Result<(), String> {
    std::thread::sleep(Duration::from_millis(500));
    let (forwards, now) = (s.trail(rid).forwards.len(), s.inputs());
    if forwards == 0 && now == before {
        return Ok(());
    }
    Err(format!(
        "{forwards} calls went to the driver; fixture log {before:?} -> {now:?}"
    ))
}

/// `f`: another app's window covers the pad.
fn step_f(s: &mut Session, other: &WindowRecord, other_log: &Path) -> Verdict {
    let w = listed(s.wid).expect("granted window");
    let (before, theirs) = (s.inputs(), inputs(other_log));
    let to = s.above_bottom(&w, 120.0, 40.0);
    let reply = s.drag("f1", &w, to);
    let clean = untouched(s, "f1", &before);
    let detail = format!(
        "code {}, cover {} of pid {}",
        reply["code"], other.window_id, other.pid
    );
    if reply["code"] == json!(REFUSAL) && clean.is_ok() && inputs(other_log) == theirs {
        (PASS, detail)
    } else {
        (FAIL, format!("{detail}; {clean:?}"))
    }
}

/// `d`: the drag ends on a point the banner took a moment ago.
fn step_d(s: &mut Session, w: &WindowRecord, target: Point) -> Verdict {
    let before = s.inputs();
    let to = s.window_point(w, target);
    let reply = s.drag("d1", w, to);
    let trail = s.trail("d1");
    let waits = trail.refused.iter().filter(|c| *c == NOTIFICATION).count();
    let detail = format!(
        "{waits} notification refusals, {} forwards, code {}, waited_ms {}",
        trail.forwards.len(),
        reply["code"],
        reply["waited_ms"]
    );
    if waits != trail.refused.len() {
        return (FAIL, format!("{detail}; refusals {:?}", trail.refused));
    }
    if reply["code"] == json!(NOTIFICATION) {
        return match untouched(s, "d1", &before) {
            Ok(()) => (PASS, format!("{detail}; refused to the end of the wait")),
            Err(e) => (FAIL, format!("{detail}; {e}")),
        };
    }
    if waits == 0 {
        // Sent at once: wrong if the banner still has the point, else it was too short.
        let still = notification_at(target);
        return (
            if still { FAIL } else { OPEN },
            format!("{detail}; sent on the first check, banner still there: {still}"),
        );
    }
    let last = trail
        .forwards
        .first()
        .map(|f| f["notification_retry"].clone());
    if reply["ok"] == json!(true)
        && trail.forwards.len() == 1
        && last == Some(json!(waits))
        && s.landed("drag ", &before, 5)
    {
        (
            PASS,
            format!("{detail}; sent once after the banner cleared, and it landed"),
        )
    } else {
        (
            FAIL,
            format!("{detail}; reply {reply}; log {:?}", s.inputs()),
        )
    }
}

/// `e`: the drag ends on the open panel.
fn step_e(s: &mut Session, w: &WindowRecord, target: Point) -> Verdict {
    let before = s.inputs();
    let to = s.window_point(w, target);
    let reply = s.drag("e1", w, to);
    let clean = untouched(s, "e1", &before);
    let still = notification_at(target);
    let detail = format!(
        "code {}, waited_ms {}, panel still at the point: {still}, {clean:?}",
        reply["code"], reply["waited_ms"]
    );
    match (reply["code"] == json!(NOTIFICATION) && clean.is_ok(), still) {
        (true, true) => (PASS, detail),
        (false, true) => (FAIL, detail),
        (_, false) => (OPEN, detail),
    }
}

/// `c` and `g`: input beside the panel lands while the display-sized window is up.
///
/// The window must be up in every sample from before the call to the broker's
/// forward record; the event itself may close the panel.
fn beside(s: &mut Session, w: &WindowRecord, rid: &str, kind: &str) -> Verdict {
    let before = s.inputs();
    let first = (wall_clock()(), overlay_up(w));
    let stop = Arc::new(AtomicBool::new(false));
    let (flag, granted) = (Arc::clone(&stop), *w);
    let sampler = std::thread::spawn(move || {
        let mut seen = Vec::new();
        while !flag.load(Ordering::SeqCst) {
            seen.push((wall_clock()(), overlay_up(&granted)));
            std::thread::sleep(Duration::from_millis(50));
        }
        seen
    });
    let reply = if kind == "drag " {
        let to = s.above_bottom(w, 120.0, 40.0);
        s.drag(rid, w, to)
    } else {
        let at = s.above_bottom(w, 80.0, 60.0);
        let args = json!({"x": at.0, "y": at.1, "direction": "down", "by": "line", "amount": 2});
        s.call(rid, SCROLL_AT_TOOL, args)
    };
    let landed = reply["ok"] == json!(true) && s.landed(kind, &before, 5);
    stop.store(true, Ordering::SeqCst);
    let mut samples = vec![first];
    samples.extend(sampler.join().expect("sampler"));
    let trail = s.trail(rid);
    let sent = trail.forwards.first().and_then(|f| f["ts"].as_f64());
    let until: Vec<bool> = samples
        .iter()
        .filter(|(t, _)| sent.is_none_or(|end| *t <= end))
        .map(|(_, up)| *up)
        .collect();
    let up = until.iter().filter(|u| **u).count();
    let detail = format!(
        "code {}, landed {landed}, window up in {up} of {} samples before the event ({} of {} in all), refusals {:?}",
        reply["code"],
        until.len(),
        samples.iter().filter(|(_, u)| *u).count(),
        samples.len(),
        trail.refused
    );
    if until.len() < 2 || up != until.len() {
        (OPEN, detail)
    } else if landed && trail.refused.is_empty() {
        (PASS, detail)
    } else {
        (FAIL, detail)
    }
}

/// `a` and `b`: the verdict of one reading.
fn reading(got: &Result<Reading, String>) -> Verdict {
    match got {
        Ok(r) if r.proves() && r.other.is_empty() => (PASS, r.text()),
        Ok(r) => (OPEN, r.text()),
        Err(e) => (OPEN, e.clone()),
    }
}

#[test]
#[ignore = "live: drives CuaDriver.app and SignedCheck fixtures, moves the pointer; needs TRUSTY_SANDBOX=1, an unlocked screen and a person at Notification Center"]
fn live_drag_and_scroll_beside_notification_center() {
    assert_eq!(
        std::env::var("TRUSTY_SANDBOX").as_deref(),
        Ok("1"),
        "run only with the environment of scripts/sandbox_computer_daemon.sh"
    );
    let mut live = Live::new("tcomp-nc");
    let (pid, wid, log) = live.launch("granted", &["SIGNEDCHECK_POINTER=1"]);
    let (other_pid, other_wid, other_log) = live.launch("other", &["SIGNEDCHECK_POINTER=1"]);
    let state = live.dir.join("state");
    let sup = Supervisor::new(CuaAppLauncher, &state).expect("supervisor");
    let dialog = FakeDialog::confirming();
    let broker = Arc::new(Broker::new(sup, &state, wall_clock(), dialog.clone()).expect("broker"));
    let mut server = BrokerServer::bind(&state).expect("bind");
    server.spawn(Arc::clone(&broker));
    let minted = consent(
        &server.operator,
        &dialog,
        &json!({"op": "grant_request", "bundle_id": FIXTURE_BUNDLE, "pid": pid,
            "window_id": wid, "tools": [GRANT_FLAG, window_mgmt::GRANT_FLAG]}),
    );
    let field = |v: &Value| v.as_str().unwrap_or_else(|| panic!("{minted}")).to_owned();
    let (grant, code) = (
        field(&minted["result"]["grant"]["id"]),
        field(&minted["result"]["code"]),
    );
    let mut conn = Conn::open(&server.agent);
    let held = conn.send(&json!({"op": "connect", "code": code}));
    assert_eq!(held["result"]["lease"], "held", "{held}");
    let display = main_display();
    let mut s = Session {
        conn,
        grant,
        pid,
        wid,
        audit: state.join("audit.jsonl"),
        log,
        scale: display.scale_factor().expect("scale"),
    };
    let mut steps: Vec<(&str, Verdict)> = Vec::new();
    let mut note = |step: &'static str, v: Verdict| {
        println!("LIVE13511 {step} {} {}", v.0, v.1);
        steps.push((step, v));
    };

    let other = wait_for("the second window", 10, || listed(other_wid));
    note("f", step_f(&mut s, &other, &other_log));
    // SAFETY: a pid this test launched.
    unsafe { libc::kill(other_pid as i32, libc::SIGTERM) };
    let front = s.call("w1", FOCUS_TOOL, json!({}));
    assert_eq!(front["ok"], true, "{front}");
    // Under the corner where banners and the panel show, with the drag pad left of them.
    let corner = (display.x + display.width - 560.0, display.y + 40.0);
    let w = s.move_to("w2", corner.0, corner.1);

    println!("LIVE13511 NEED banner");
    let got = poll_grid(wid, 12);
    note("a", reading(&got));
    match got.as_ref().ok().and_then(|r| r.notification.first()) {
        Some(p) => note("d", step_d(&mut s, &w, *p)),
        None => note("d", (OPEN, "no banner over the window".into())),
    }

    // The banner must be gone, or it could stand in for the panel.
    let gone = Instant::now() + Duration::from_secs(12);
    let clear = loop {
        let clear = read_grid(wid).is_ok_and(|r| r.notification.is_empty());
        if clear || Instant::now() >= gone {
            break clear;
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    println!("banner cleared: {clear}");
    println!("LIVE13511 NEED panel");
    let got = if clear {
        poll_grid(wid, 45).and_then(|first| {
            // Open means it stays: the same answer 7 s later, longer than a banner shows.
            println!("first panel reading: {}", first.text());
            std::thread::sleep(Duration::from_secs(7));
            read_grid(wid)
        })
    } else {
        Err("the banner did not clear, so the panel cannot be told from it".into())
    };
    note("b", reading(&got));
    match got.as_ref().ok().and_then(|r| r.notification.first()) {
        Some(p) => note("e", step_e(&mut s, &w, *p)),
        None => note("e", (OPEN, "no open panel over the window".into())),
    }
    let far = s.move_to("w3", display.x + 200.0, display.y + 300.0);
    note("g", beside(&mut s, &far, "g1", "scroll "));
    note("c", beside(&mut s, &far, "c1", "drag "));

    let _ = broker.lock().supervisor.stop();
    drop(live);
    let short: Vec<_> = steps.iter().filter(|(_, v)| v.0 != PASS).collect();
    assert!(short.is_empty(), "steps without PASS: {short:?}");
}

/// The mouse-event query answers from this process, whoever started it.
///
/// What: read-only. Asks for a grid over the main display and wants a window
/// at every point: the desktop itself is one. A launchd job without a window
/// server connection would get an error, a hang or zeros, and the broker
/// would then refuse every drag and scroll.
#[test]
#[ignore = "live, read-only: needs a logged-in desktop session"]
fn live_hit_tester_names_windows() {
    let d = main_display();
    let points: Vec<Point> = [0.2, 0.5, 0.8]
        .iter()
        .flat_map(|fx| [0.0, 0.2, 0.5, 1.0].map(|fy| (*fx, fy)))
        .map(|(fx, fy)| (d.x + d.width * fx, d.y + (d.height - 1.0) * fy))
        .collect();
    let began = Instant::now();
    let hits = SystemHitTester::default().windows_at(&points);
    println!("LIVE13511 hits {:?} in {:?}", hits, began.elapsed());
    let hits = hits.expect("the mouse-event query");
    assert_eq!(hits.len(), points.len());
    assert!(
        hits.iter().all(|h| *h != 0),
        "no window at a point: {hits:?}"
    );
}
