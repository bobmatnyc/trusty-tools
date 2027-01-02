//! The mouse-event gate of a drag and a scroll (#13511).
//!
//! Why: the window list says where windows are, not which one takes a mouse
//! event, so the gate must skip a display-sized overlay without knowing
//! whether it shows anything. macOS answers that question itself.
//! What: [`HitTester`] names the window a mouse-down would reach at each
//! point; [`check`] refuses unless every answer is the granted window. It
//! runs after the window-order gate and never replaces it.
//! [`SystemHitTester`] asks `NSWindow windowNumberAtPoint` from a short
//! `osascript` child, so the query has its own main thread and AppKit
//! connection and a deadline; the broker process never loads AppKit.
//! Gaps: only sampled points are asked. A drag is sampled every
//! [`DRAG_STEP`] points, so something narrower between two samples is missed.
//! An element scroll, whose point the broker does not know, is sampled on a
//! [`GRID_STEP`] grid; something smaller than a cell can be missed. A window
//! that appears after the answer is missed too.
//! Test: `tests/hit_test.rs`, `mouse_event_owner_decides_the_drag` (`tests/pointer.rs`).

use std::time::Duration;

use crate::clipboard_io::capture;
use crate::host::Display;
use crate::pointer::Refusal;
use crate::window_order::{REFUSAL, UNAVAILABLE, WindowRecord, refuse_covers};

/// A point on the desktop: top-left origin, in points.
pub type Point = (f64, f64);

/// The largest distance between two asked points of a drag path.
pub const DRAG_STEP: f64 = 8.0;
/// The largest side of a grid cell over the window of an element scroll.
pub const GRID_STEP: f64 = 40.0;
/// The most points one check asks about; more is refused.
pub const MAX_POINTS: usize = 4096;
/// How long one query may run; it holds the broker's lock.
pub const TIMEOUT: Duration = Duration::from_secs(5);

/// JXA: the window number at each `x,y` argument, space-separated. AppKit's
/// y axis runs up from the bottom of the first screen, and a whole number lies
/// between two rows, so the middle of the point's own row is asked: the top
/// row of a window counts, and so does the bottom row of the screen.
const SCRIPT: &str = "function run(argv) {\
  ObjC.import('AppKit');\
  $.NSApplicationLoad();\
  var h = $.NSScreen.screens.objectAtIndex(0).frame.size.height;\
  return argv.map(function (p) {\
    var q = p.split(',').map(Number);\
    return $.NSWindow.windowNumberAtPointBelowWindowWithWindowNumber($.NSMakePoint(q[0], h - Math.floor(q[1]) - 0.5), 0);\
  }).join(' ');\
}";

/// Names the window that would receive a mouse-down.
pub trait HitTester: Send + Sync {
    /// One window number per point, in order; 0 where no window takes it.
    fn windows_at(&self, points: &[Point]) -> Result<Vec<u64>, String>;
}

/// macOS's own answer, through `/usr/bin/osascript`.
pub struct SystemHitTester {
    /// The program, `/usr/bin/osascript` outside tests.
    pub program: String,
    /// The deadline of one run.
    pub timeout: Duration,
}

impl Default for SystemHitTester {
    fn default() -> SystemHitTester {
        SystemHitTester {
            program: "/usr/bin/osascript".into(),
            timeout: TIMEOUT,
        }
    }
}

impl HitTester for SystemHitTester {
    /// Test: `system_hit_tester_fails_closed`; live: `tests/live_pointer.rs`.
    fn windows_at(&self, points: &[Point]) -> Result<Vec<u64>, String> {
        let mut argv: Vec<String> = [self.program.as_str(), "-l", "JavaScript", "-e", SCRIPT]
            .map(str::to_owned)
            .into();
        // `--` keeps a negative coordinate from being read as an option.
        argv.push("--".into());
        argv.extend(points.iter().map(|(x, y)| format!("{x:.2},{y:.2}")));
        let limit = 64 + points.len() * 24;
        let out = capture(&argv, limit, self.timeout)?;
        if out.len() >= limit {
            return Err("the mouse-event answer is too long".into());
        }
        String::from_utf8_lossy(&out)
            .split_whitespace()
            .map(|n| {
                n.parse::<u64>()
                    .map_err(|_| format!("{n:?} is not a window number"))
            })
            .collect()
    }
}

fn unavailable(detail: &str) -> Refusal {
    (UNAVAILABLE, detail.to_owned())
}

/// The points to ask along a drag path, at most [`DRAG_STEP`] apart.
///
/// Postcondition: every point of `path` is in the answer.
/// Test: `drag_samples_keep_both_ends_and_the_step`.
pub fn along(path: &[Point]) -> Result<Vec<Point>, Refusal> {
    let mut out: Vec<Point> = path.first().copied().into_iter().collect();
    for pair in path.windows(2) {
        let ((ax, ay), (bx, by)) = (pair[0], pair[1]);
        let steps = ((bx - ax).hypot(by - ay) / DRAG_STEP).ceil();
        if !steps.is_finite() || steps > MAX_POINTS as f64 {
            return Err(unavailable("the drag path is too long to check"));
        }
        let n = (steps as u32).max(1);
        out.extend((1..=n).map(|i| {
            let t = f64::from(i) / f64::from(n);
            (ax + (bx - ax) * t, ay + (by - ay) * t)
        }));
    }
    Ok(out)
}

/// The points to ask over the whole of `w`: the centres of a grid of cells.
///
/// What: a cell is at most [`GRID_STEP`] on a side; centres stay clear of a
/// window's rounded corners. A centre on no listed display is left out, since
/// no scroll reaches it; with no display listed every centre is kept.
/// Test: `grid_covers_the_window_on_its_displays`.
pub fn over(w: &WindowRecord, displays: &[Display]) -> Result<Vec<Point>, Refusal> {
    let (nx, ny) = (
        (w.width / GRID_STEP).ceil().max(1.0),
        (w.height / GRID_STEP).ceil().max(1.0),
    );
    if !(nx * ny).is_finite() || nx * ny > MAX_POINTS as f64 {
        return Err(unavailable("the window is too large to check"));
    }
    let on_display = |(x, y): &Point| {
        displays.is_empty()
            || displays
                .iter()
                .any(|d| *x >= d.x && *x < d.x + d.width && *y >= d.y && *y < d.y + d.height)
    };
    Ok((0..ny as u32)
        .flat_map(|j| (0..nx as u32).map(move |i| (f64::from(i), f64::from(j))))
        .map(|(i, j)| {
            (
                w.x + (i + 0.5) * w.width / nx,
                w.y + (j + 0.5) * w.height / ny,
            )
        })
        .filter(on_display)
        .collect())
}

/// Refuse unless `granted` takes the mouse event at every one of `points`.
///
/// What: refuses [`UNAVAILABLE`] when there is no point, a point is not
/// finite, there are more than [`MAX_POINTS`], the query fails, or it does
/// not answer once per point. Another window in `windows` refuses as a cover
/// (a system notification keeps its own code and wait,
/// #11813). A window that `windows` does not hold may have come up since that
/// read: `reread` is asked once, only to name it. No window, or one that stays
/// unknown, refuses [`REFUSAL`]. A re-read never turns a refusal into a pass.
/// Postcondition: `Ok(n)` means `n` = `points.len()` > 0 answers, each `granted`.
/// Test: `only_the_granted_window_at_every_point_passes`,
/// `a_window_newer_than_the_list_is_named_by_one_reread`.
pub fn check(
    tester: &dyn HitTester,
    windows: &[WindowRecord],
    granted: u64,
    points: &[Point],
    notification: &dyn Fn(&WindowRecord) -> bool,
    reread: &dyn Fn() -> Result<Vec<WindowRecord>, String>,
) -> Result<usize, Refusal> {
    let finite = points.iter().all(|(x, y)| x.is_finite() && y.is_finite());
    if points.is_empty() || points.len() > MAX_POINTS || !finite {
        return Err(unavailable("no usable screen point of the window to check"));
    }
    let hits = tester
        .windows_at(points)
        .map_err(|e| (UNAVAILABLE, format!("the mouse-event check failed: {e}")))?;
    if hits.len() != points.len() {
        return Err(unavailable("the mouse-event check answered in part"));
    }
    let listed = |hit: u64| windows.iter().any(|w| w.window_id == hit);
    let newer = hits.iter().any(|h| *h != 0 && *h != granted && !listed(*h));
    // An unreadable list names nothing: the window stays unknown and refuses.
    let fresh = if newer {
        reread().unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut covers = Vec::new();
    for ((x, y), hit) in points.iter().zip(&hits) {
        if *hit == granted {
            continue;
        }
        let known = windows.iter().chain(&fresh).find(|w| w.window_id == *hit);
        let Some(w) = known else {
            return Err((
                REFUSAL,
                format!(
                    "at ({x:.0}, {y:.0}) macOS gives the mouse event to window {hit} (0 is none), \
                     not to the granted window; focus the granted window and keep it on screen"
                ),
            ));
        };
        covers.push(w);
    }
    refuse_covers(&covers, notification, "where the mouse event lands")?;
    Ok(points.len())
}
