//! The window-on-top gate of `drag_at` (issue #11756): the path mapping from
//! capture pixels to desktop points, the covering test against every window
//! in front of the granted one, and the fail-closed refusals; the naming of a
//! cover made only of system notifications (#11813); the display-sized
//! Notification Center overlay that is no cover in this gate, and the window order a
//! refused menu call records (#13511).

use std::collections::HashMap;

use trusty_computer::host::Display;
use trusty_computer::pointer::Frame;
use trusty_computer::window_order::{
    DOCK, DOCK_BAND, DOCK_LAYER, Extent, NOTIFICATION, NOTIFICATION_CENTER, ORDER_REPORT_MAX,
    REFUSAL, SystemWindowLister, UNAVAILABLE, WindowLister, WindowRecord, extent,
    is_display_overlay, is_notification, on_top, on_top_with, order_report, window_clear,
};

const PID: u32 = 100;
const WID: u64 = 1;

fn win(window_id: u64, pid: u32, layer: i64, rect: (f64, f64, f64, f64)) -> WindowRecord {
    WindowRecord {
        window_id,
        pid,
        layer,
        x: rect.0,
        y: rect.1,
        width: rect.2,
        height: rect.3,
    }
}

/// The granted window: 400 x 200 points at (100, 100), captured at 2x.
fn granted() -> WindowRecord {
    win(WID, PID, 0, (100.0, 100.0, 400.0, 200.0))
}

const FRAME: Frame = Frame {
    width: 800.0,
    height: 400.0,
};

/// Pixels (10, 10) -> (100, 10): desktop points (105, 105) -> (150, 105).
const PATH: [(f64, f64); 2] = [(10.0, 10.0), (100.0, 10.0)];

fn code(windows: &[WindowRecord], frame: Frame, path: &[(f64, f64)]) -> Option<&'static str> {
    on_top(windows, PID, WID, frame, path).err().map(|(c, _)| c)
}

#[test]
fn covered_path_is_refused_and_clear_path_admitted() {
    // A window behind the granted one never counts, even over the path.
    let behind = win(9, 7, 0, (0.0, 0.0, 1000.0, 1000.0));
    let ok = on_top(&[granted(), behind], PID, WID, FRAME, &PATH).expect("on top");
    assert_eq!(ok["windows_in_front"], 0);
    // A window in front, clear of the path, is allowed: just past the end point.
    let beside = win(9, 7, 0, (151.0, 100.0, 50.0, 50.0));
    let ok = on_top(&[beside, granted()], PID, WID, FRAME, &PATH).expect("clear path");
    assert_eq!(ok["windows_in_front"], 1);
    for (label, rect) in [
        ("start", (90.0, 90.0, 20.0, 20.0)),
        ("end", (140.0, 100.0, 20.0, 10.0)),
        ("middle only", (120.0, 104.0, 5.0, 5.0)),
        ("touching the end at its edge", (150.0, 105.0, 10.0, 10.0)),
    ] {
        for (pid, layer) in [(7, 0), (PID, 0), (7, 3), (7, 25)] {
            let front = win(9, pid, layer, rect);
            assert_eq!(
                code(&[front, granted()], FRAME, &PATH),
                Some(REFUSAL),
                "{label}: pid {pid} layer {layer}"
            );
        }
    }
    // A window with no finite frame is taken to cover everything.
    let unknown = win(9, 7, 0, (f64::NAN, 0.0, 1.0, 1.0));
    assert_eq!(code(&[unknown, granted()], FRAME, &PATH), Some(REFUSAL));
}

#[test]
fn granted_window_must_be_listed_once_under_its_pid() {
    let other = win(9, 7, 0, (0.0, 0.0, 10.0, 10.0));
    let foreign = win(WID, PID + 1, 0, (100.0, 100.0, 400.0, 200.0));
    for (label, list) in [
        ("not on screen", vec![other]),
        ("nothing listed", vec![]),
        ("another pid", vec![foreign]),
        ("listed twice", vec![granted(), granted()]),
    ] {
        assert_eq!(code(&list, FRAME, &PATH), Some(REFUSAL), "{label}");
    }
}

#[test]
fn capture_and_bounds_must_share_one_scale() {
    // A capture without the title bar is shorter than the window's bounds.
    let short = Frame {
        width: 800.0,
        height: 340.0,
    };
    assert_eq!(code(&[granted()], short, &PATH), Some(UNAVAILABLE));
    // A one-pixel rounding of a 2x capture is within tolerance.
    let rounded = Frame {
        width: 801.0,
        height: 400.0,
    };
    assert!(on_top(&[granted()], PID, WID, rounded, &PATH).is_ok());
}

#[test]
fn dock_window_covers_only_its_edge_bands() {
    let code = |list: &[WindowRecord], frame: Frame, path: &[(f64, f64)]| {
        on_top_with(list, PID, WID, frame, path, &is_nc, &dock_at_its_layer)
            .err()
            .map(|(c, _)| c)
    };
    let display = (0.0, 0.0, 3440.0, 1440.0);
    // Not the pid `NC`, whose covers refuse with the notification code.
    let dock = win(27, 56, DOCK_LAYER, display);
    // The granted window spans the display's lower edge band.
    let low = win(WID, PID, 0, (100.0, 1000.0, 800.0, 400.0));
    let frame = Frame {
        width: 1600.0,
        height: 800.0,
    };
    let top = 1440.0 - DOCK_BAND - 1000.0;
    // Inside the display, clear of every band: admitted.
    let clear = [(400.0, 20.0), (1200.0, 2.0 * top - 2.0)];
    assert_eq!(code(&[dock, low], frame, &clear), None);
    // Into the bottom band, or the left band.
    let bottom = [(400.0, 20.0), (400.0, 2.0 * top + 2.0)];
    assert_eq!(code(&[dock, low], frame, &bottom), Some(REFUSAL));
    let left = [(400.0, 20.0), (2.0 * (DOCK_BAND - 100.0) - 2.0, 20.0)];
    assert_eq!(code(&[dock, low], frame, &left), Some(REFUSAL));
    // Any other layer covers its whole frame.
    let overlay = win(27, 56, DOCK_LAYER + 1, display);
    assert_eq!(code(&[overlay, low], frame, &clear), Some(REFUSAL));
}

/// The notification process's pid in these tests.
const NC: u32 = 55;

/// A banner at layer 21 over the start of [`PATH`] (desktop point (105, 105)).
fn banner(pid: u32, layer: i64) -> WindowRecord {
    win(37, pid, layer, (90.0, 90.0, 300.0, 80.0))
}

/// Executables by pid; an unlisted pid fails the lookup.
struct Executables(HashMap<u32, &'static str>);

impl WindowLister for Executables {
    fn on_screen(&self) -> Result<Vec<WindowRecord>, String> {
        Err("not used".into())
    }

    fn executable(&self, pid: u32) -> Result<String, String> {
        self.0
            .get(&pid)
            .map(|p| (*p).to_owned())
            .ok_or_else(|| format!("pid {pid}: no executable"))
    }
}

/// #11813: a banner cover refuses with its own code and an operator message;
/// a banner plus an app window is an ordinary cover; a banner off the path
/// does not refuse; without a classifier the banner is an ordinary cover.
#[test]
fn notification_cover_refuses_with_its_own_code() {
    let (code, detail) = refused(&[banner(NC, 21), granted()]);
    assert_eq!(code, NOTIFICATION);
    for part in [
        "window 37",
        "pid 55",
        "layer 21",
        "an operator must dismiss",
    ] {
        assert!(detail.contains(part), "{part}: {detail}");
    }
    assert!(
        !detail.contains("focus the granted window first"),
        "{detail}"
    );
    // Another app's window also covers: focusing can help, so it is named.
    let app = win(9, 7, 0, (140.0, 100.0, 20.0, 10.0));
    let (code, detail) = refused(&[banner(NC, 21), app, granted()]);
    assert_eq!(code, REFUSAL);
    assert!(detail.contains("window 9 of pid 7"), "{detail}");
    // Off the path: the drag is admitted as before.
    let aside = win(37, NC, 21, (600.0, 0.0, 300.0, 80.0));
    assert!(on_top_with(&[aside, granted()], PID, WID, FRAME, &PATH, &is_nc, &whole).is_ok());
    // `on_top` names no notification: the #11756 refusal stands.
    assert_eq!(code_of(&[banner(NC, 21), granted()]), Some(REFUSAL));
}

fn code_of(windows: &[WindowRecord]) -> Option<&'static str> {
    code(windows, FRAME, &PATH)
}

/// Windows of pid [`NC`] are the notifications.
fn is_nc(w: &WindowRecord) -> bool {
    w.pid == NC
}

/// Every window covers its whole frame (#13511).
fn whole(_: &WindowRecord, _: &WindowRecord) -> Extent {
    Extent::Frame
}

/// A window at [`DOCK_LAYER`] is the Dock's; any other covers its frame.
fn dock_at_its_layer(_: &WindowRecord, w: &WindowRecord) -> Extent {
    if w.layer == DOCK_LAYER {
        Extent::DockEdges
    } else {
        Extent::Frame
    }
}

/// The refusal of a drag along [`PATH`] over `list`, [`is_nc`] naming notifications.
fn refused(list: &[WindowRecord]) -> (&'static str, String) {
    on_top_with(list, PID, WID, FRAME, &PATH, &is_nc, &whole).expect_err("covered")
}

/// #11813: only a raised window of the process running the system
/// executable is a notification; a lookalike path, a failed lookup or a
/// layer-0 window of that process is not.
#[test]
fn notification_needs_the_system_executable_and_a_raised_layer() {
    let lister = Executables(HashMap::from([
        (NC, NOTIFICATION_CENTER),
        (
            66,
            "/Applications/NotificationCenter.app/Contents/MacOS/NotificationCenter",
        ),
        (
            67,
            "/private/tmp/System/Library/CoreServices/NotificationCenter.app/Contents/MacOS/NotificationCenter",
        ),
    ]));
    assert!(is_notification(&lister, &banner(NC, 21)));
    assert!(is_notification(&lister, &banner(NC, 25)));
    for (label, w) in [
        ("lookalike path", banner(66, 21)),
        ("system path under another root", banner(67, 21)),
        ("lookup fails", banner(68, 21)),
        ("normal layer", banner(NC, 0)),
        ("below normal", banner(NC, -1)),
    ] {
        assert!(!is_notification(&lister, &w), "{label}");
    }
}

/// #11813: the system lister reads a real executable path from the kernel
/// (this test's own binary) and fails closed for a pid out of range.
#[test]
fn system_lister_reads_the_executable_of_a_pid() {
    let read = SystemWindowLister.executable(std::process::id());
    if cfg!(target_os = "macos") {
        let path = read.expect("own executable");
        let own = std::env::current_exe().expect("current exe");
        assert_eq!(
            std::fs::canonicalize(&path).expect("canonical path"),
            std::fs::canonicalize(own).expect("canonical exe"),
        );
    } else {
        assert!(read.is_err(), "off macOS every lookup fails");
    }
    assert!(SystemWindowLister.executable(u32::MAX).is_err());
}

/// #13163 (T14): any overlap of the granted frame by a window in front
/// refuses; a shared edge, a window behind, and a Dock band away from the
/// window do not; a banner-only cover names the notification; a non-finite
/// cover and a missing granted window fail closed.
#[test]
fn window_clear_refuses_any_overlap_of_the_granted_frame() {
    let clear = |list: &[WindowRecord]| {
        window_clear(list, PID, WID, &is_nc, &dock_at_its_layer)
            .err()
            .map(|(c, _)| c)
    };
    assert_eq!(clear(&[granted()]), None);
    let corner = win(9, 7, 0, (490.0, 290.0, 50.0, 50.0));
    assert_eq!(clear(&[corner, granted()]), Some(REFUSAL));
    assert_eq!(
        clear(&[granted(), corner]),
        None,
        "a window behind does not cover"
    );
    let edge = win(9, 7, 0, (500.0, 100.0, 50.0, 200.0));
    assert_eq!(
        clear(&[edge, granted()]),
        None,
        "a shared edge is not an overlap"
    );
    // The granted window sits 100 points in: inside the Dock's left band, clear of the others.
    let display = (0.0, 0.0, 2560.0, 1440.0);
    let dock = win(27, 56, DOCK_LAYER, display);
    assert_eq!(clear(&[dock, granted()]), Some(REFUSAL));
    let inland = win(WID, PID, 0, (400.0, 400.0, 400.0, 200.0));
    assert_eq!(
        clear(&[dock, inland]),
        None,
        "a Dock band away from the window"
    );
    assert_eq!(clear(&[banner(NC, 21), granted()]), Some(NOTIFICATION));
    let broken = win(9, 7, 0, (f64::NAN, 0.0, 1.0, 1.0));
    assert_eq!(clear(&[broken, granted()]), Some(REFUSAL));
    assert_eq!(clear(&[]), Some(REFUSAL));
    assert_eq!(
        clear(&[win(WID, 8, 0, (100.0, 100.0, 400.0, 200.0))]),
        Some(REFUSAL)
    );
}

/// The main display of these tests: 3440 x 1440 points at the origin (#13511).
fn display(x: f64, y: f64, width: f64, height: f64) -> Display {
    Display {
        id: 1,
        main: true,
        x,
        y,
        width,
        height,
        pixel_width: width as u64,
        pixel_height: height as u64,
    }
}

/// The widget overlay of `pid` at `layer`, the size of [`display`] at the origin.
fn overlay(pid: u32, layer: i64) -> WindowRecord {
    win(19, pid, layer, (0.0, 0.0, 3440.0, 1440.0))
}

/// #13511: only a raised window of the process running the system
/// executable whose bounds hold the whole display of the granted window is
/// the overlay. A lookalike executable, a failed lookup, a layer at or below
/// 0, a banner-sized window, a window one point short of the display, a
/// display other than the granted window's, and no display list are not.
#[test]
fn display_overlay_needs_the_system_owner_a_raised_layer_and_the_display() {
    let lister = Executables(HashMap::from([
        (NC, NOTIFICATION_CENTER),
        (
            66,
            "/Applications/NotificationCenter.app/Contents/MacOS/NotificationCenter",
        ),
    ]));
    let main = [display(0.0, 0.0, 3440.0, 1440.0)];
    assert!(is_display_overlay(
        &lister,
        &main,
        &granted(),
        &overlay(NC, 21)
    ));
    let larger = win(19, NC, 21, (-10.0, -10.0, 3460.0, 1460.0));
    assert!(is_display_overlay(&lister, &main, &granted(), &larger));
    let short = win(19, NC, 21, (0.0, 0.0, 3439.0, 1440.0));
    let side = [
        display(0.0, 0.0, 3440.0, 1440.0),
        display(3440.0, 0.0, 1920.0, 1080.0),
    ];
    let on_side = win(WID, PID, 0, (3500.0, 100.0, 400.0, 200.0));
    for (label, displays, g, w) in [
        ("another process", &main[..], granted(), overlay(66, 21)),
        ("lookup fails", &main[..], granted(), overlay(68, 21)),
        ("normal layer", &main[..], granted(), overlay(NC, 0)),
        ("below normal", &main[..], granted(), overlay(NC, -1)),
        ("banner", &main[..], granted(), banner(NC, 21)),
        ("one point short", &main[..], granted(), short),
        (
            "granted on another display",
            &side[..],
            on_side,
            overlay(NC, 21),
        ),
        ("no display list", &[][..], granted(), overlay(NC, 21)),
    ] {
        assert!(!is_display_overlay(&lister, displays, &g, &w), "{label}");
    }
}

/// #13511: only a window at the Dock's layer whose owner runs the system Dock
/// executable is reduced to its edge bands; a lookalike, a failed lookup and
/// the Dock's window at another layer cover their whole frame.
#[test]
fn dock_edges_need_the_system_dock_owner() {
    let lister = Executables(HashMap::from([
        (56, DOCK),
        (66, "/Applications/Dock.app/Contents/MacOS/Dock"),
        (NC, NOTIFICATION_CENTER),
    ]));
    let main = [display(0.0, 0.0, 3440.0, 1440.0)];
    for (label, w, want) in [
        ("Dock", overlay(56, DOCK_LAYER), Extent::DockEdges),
        ("lookalike", overlay(66, DOCK_LAYER), Extent::Frame),
        ("lookup fails", overlay(68, DOCK_LAYER), Extent::Frame),
        ("Dock, other layer", overlay(56, 21), Extent::Frame),
        ("widget overlay", overlay(NC, 21), Extent::Nothing),
    ] {
        assert_eq!(extent(&lister, &main, &granted(), &w), want, "{label}");
    }
}

/// #13511: both gates skip a window `extent` empties and nothing else; with
/// no overlay the same list refuses as before.
#[test]
fn overlay_is_skipped_by_both_gates_and_nothing_else_is() {
    let is_overlay = |_: &WindowRecord, w: &WindowRecord| {
        if w.window_id == 19 {
            Extent::Nothing
        } else {
            Extent::Frame
        }
    };
    let list = [overlay(NC, 21), granted()];
    assert!(on_top_with(&list, PID, WID, FRAME, &PATH, &is_nc, &is_overlay).is_ok());
    assert!(window_clear(&list, PID, WID, &is_nc, &is_overlay).is_ok());
    assert_eq!(refused(&list).0, NOTIFICATION);
    // A cover beside the overlay still refuses on both gates.
    let app = win(9, 7, 0, (140.0, 100.0, 20.0, 10.0));
    let list = [overlay(NC, 21), app, granted()];
    let drag = on_top_with(&list, PID, WID, FRAME, &PATH, &is_nc, &is_overlay);
    assert_eq!(drag.err().map(|(c, _)| c), Some(REFUSAL));
    let scroll = window_clear(&list, PID, WID, &is_nc, &is_overlay);
    assert_eq!(scroll.err().map(|(c, _)| c), Some(REFUSAL));
}

/// #13511: the report lists pid, layer and bounds of each window in front
/// of the target, never a title; the first layer-0 window is named; an
/// unlisted target lists the whole order, capped.
#[test]
fn order_report_lists_the_windows_in_front_without_titles() {
    let app = win(9, 7, 0, (140.0, 100.0, 20.0, 10.0));
    let report = order_report(&[overlay(NC, 21), app, granted()], WID);
    assert_eq!(report["target_listed"], true);
    let in_front = report["in_front"].as_array().expect("in_front");
    assert_eq!(in_front.len(), 2);
    assert_eq!(
        in_front[0],
        serde_json::json!({"window_id": 19, "pid": NC, "layer": 21,
            "x": 0.0, "y": 0.0, "width": 3440.0, "height": 1440.0})
    );
    assert_eq!(report["front_normal"]["window_id"], 9);
    assert!(!report.to_string().contains("title"), "{report}");
    let many: Vec<WindowRecord> = (0..40)
        .map(|i| win(100 + i, 7, 0, (0.0, 0.0, 1.0, 1.0)))
        .collect();
    let report = order_report(&many, WID);
    assert_eq!(report["target_listed"], false);
    assert_eq!(
        report["in_front"].as_array().map(Vec::len),
        Some(ORDER_REPORT_MAX)
    );
}
