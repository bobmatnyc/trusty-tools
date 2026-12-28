//! The window-on-top gate of `drag_at` (#11756).
//!
//! Why: cua-driver 0.23.2 drags only in the foreground, posted as global
//! screen input, so the drag goes to whatever window is on top under the
//! pointer. If another window covers the granted one on the drag path, the
//! drag reaches that window's app (delegation-authority refusal; architect
//! decision fc7ec9af2b6d). The bounded daemon cannot answer this: it refuses
//! `list_windows` for any pid but the granted one
//! (`bounded_resource_outside_manifest`), so the broker reads the window
//! order itself.
//! What: a [`WindowLister`] lists the on-screen windows front to back.
//! [`SystemWindowLister`] reads CoreGraphics `CGWindowListCopyWindowInfo`
//! (number, owner pid, layer, bounds; never the title, so no Screen
//! Recording is needed). A transparent window still counts: whether it takes
//! mouse events is not in the list. [`on_top`] maps the drag path from window pixels to
//! desktop points and refuses [`REFUSAL`] unless the granted window is listed
//! once, under the granted pid, and no window in front of it, of any app or
//! layer, touches the path. The Dock's display-sized window counts only along
//! the display edges where the Dock can be ([`DOCK_BAND`]), and only when its
//! owner runs the system Dock executable ([`DOCK`], #13511).
//! #11813: [`on_top_with`] names a path covered only by system notifications
//! ([`is_notification`]) [`NOTIFICATION`], so the broker can wait for a
//! banner to clear ([`NotificationWait`]); such a cover still refuses.
//! #13511: a display-sized Notification Center window above layer 0
//! ([`is_display_overlay`]) is not a cover here, and does not admit the
//! input: [`crate::hit_test::check`] runs next and refuses where that window
//! takes the mouse event. [`order_report`] records the window order for a
//! menu the driver could not front.
//! Test: `tests/window_order.rs`; live: `tests/live_pointer.rs`.

use std::time::Duration;

use serde_json::{Value, json};

use crate::host::Display;
use crate::pointer::{Frame, Refusal};

/// The refusal code of a drag whose path the granted window does not own.
pub const REFUSAL: &str = "drag_blocked_window_not_on_top";
/// The refusal code when the window order cannot be read or mapped.
pub const UNAVAILABLE: &str = "window_order_unavailable";
/// The largest relative difference of the x and y pixel-to-point scales.
///
/// A capture is `scale` times the window's bounds on both axes; a capture
/// without the title bar or with a shadow breaks the match.
pub const SCALE_TOLERANCE: f64 = 0.02;
/// The window layer of the Dock (`kCGDockWindowLevel`).
pub const DOCK_LAYER: i64 = 20;
/// The executable of the Dock, on the sealed system volume (#13511).
pub const DOCK: &str = "/System/Library/CoreServices/Dock.app/Contents/MacOS/Dock";
/// The width, in points, of the display-edge bands the Dock's window covers.
///
/// The largest Dock tile is 128 points; the band adds room for its margin.
pub const DOCK_BAND: f64 = 160.0;
/// The refusal code of a drag whose path only system notifications cover (#11813).
pub const NOTIFICATION: &str = "drag_blocked_by_notification";
/// The executable of the process that owns macOS notification banners.
///
/// It lies on the sealed system volume, so no ordinary app can run a process
/// from this path ([`is_notification`]).
pub const NOTIFICATION_CENTER: &str =
    "/System/Library/CoreServices/NotificationCenter.app/Contents/MacOS/NotificationCenter";

/// How long, and how often, the broker re-checks a drag a notification covers (#11813).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotificationWait {
    /// The longest total pause; zero refuses on the first check.
    pub total: Duration,
    /// The pause between two checks, taken without the broker lock.
    pub poll: Duration,
}

/// The broker's default: a macOS banner shows for about 5 s; an alert stays
/// until someone dismisses it.
pub const NOTIFICATION_WAIT: NotificationWait = NotificationWait {
    total: Duration::from_secs(8),
    poll: Duration::from_millis(250),
};

/// One on-screen window as the window server reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowRecord {
    /// The window number (`window_id` of the driver).
    pub window_id: u64,
    /// The owning process.
    pub pid: u32,
    /// The window layer; 0 is a normal app window.
    pub layer: i64,
    /// The frame in desktop points, top-left origin.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Lists the on-screen windows, front to back.
pub trait WindowLister: Send + Sync {
    /// Every on-screen window of every app and layer, frontmost first.
    fn on_screen(&self) -> Result<Vec<WindowRecord>, String>;
    /// The absolute path of the executable `pid` runs (#11813).
    fn executable(&self, pid: u32) -> Result<String, String>;
}

/// The window server's own list, through CoreGraphics.
#[derive(Debug, Default)]
pub struct SystemWindowLister;

impl WindowLister for SystemWindowLister {
    fn on_screen(&self) -> Result<Vec<WindowRecord>, String> {
        cg::on_screen()
    }

    fn executable(&self, pid: u32) -> Result<String, String> {
        cg::executable(pid)
    }
}

/// True when `w` is a system notification window.
///
/// Why: a banner sits above every app window, so focusing the granted window
/// cannot clear it; the agent needs another answer (#11813).
/// What: `w` is above normal windows (layer > 0) and its owner runs exactly
/// [`NOTIFICATION_CENTER`], read from the kernel (`proc_pidpath`), not from a
/// name or bundle id the app declares. A failed lookup is `false`, so the
/// window is an ordinary cover. For a window that covers, the answer picks the
/// refusal code and whether the broker waits; [`is_display_overlay`] also
/// uses it to leave a display-sized window out of the window-order gate, and
/// [`crate::hit_test::check`] to name the window that takes the event (#13511).
/// Test: `notification_needs_the_system_executable_and_a_raised_layer`.
pub fn is_notification(lister: &dyn WindowLister, w: &WindowRecord) -> bool {
    w.layer > 0
        && lister
            .executable(w.pid)
            .is_ok_and(|path| path == NOTIFICATION_CENTER)
}

/// True when `w` is the Notification Center overlay over the granted window's display (#13511).
///
/// Why: macOS can keep one display-sized NotificationCenter window at layer
/// 21; taken whole, it covers every point, so every drag and coordinate
/// scroll was refused.
/// The list does not say whether that window shows anything (a banner, the
/// panel), so this answer does not decide alone: [`crate::hit_test::check`]
/// follows it.
/// What: true only when all hold: `w` is a system notification window
/// ([`is_notification`]: layer > 0 and its owner runs [`NOTIFICATION_CENTER`]
/// by `proc_pidpath`), and `w`'s bounds contain the whole display that holds
/// the centre of `granted`. A smaller window of that process (a banner), any
/// window of another process at any layer, a failed owner lookup, and a
/// granted window on no listed display answer `false`: the window covers.
/// Test: `display_overlay_needs_the_system_owner_a_raised_layer_and_the_display`,
/// `full_display_notification_overlay_admits_the_drag`.
pub fn is_display_overlay(
    lister: &dyn WindowLister,
    displays: &[Display],
    granted: &WindowRecord,
    w: &WindowRecord,
) -> bool {
    // #13511: geometry first, so a window that is not display-sized asks the kernel nothing.
    display_of(displays, granted).is_some_and(|d| contains_display(w, d))
        && is_notification(lister, w)
}

/// The display holding the centre of `w`; `None` when none does.
fn display_of<'a>(displays: &'a [Display], w: &WindowRecord) -> Option<&'a Display> {
    let (cx, cy) = (w.x + w.width / 2.0, w.y + w.height / 2.0);
    displays.iter().find(|d| {
        d.width > 0.0
            && d.height > 0.0
            && cx >= d.x
            && cx < d.x + d.width
            && cy >= d.y
            && cy < d.y + d.height
    })
}

/// True when the finite bounds of `w` contain all of display `d`.
fn contains_display(w: &WindowRecord, d: &Display) -> bool {
    [w.x, w.y, w.width, w.height, d.x, d.y, d.width, d.height]
        .iter()
        .all(|v| v.is_finite())
        && w.x <= d.x
        && w.y <= d.y
        && w.x + w.width >= d.x + d.width
        && w.y + w.height >= d.y + d.height
}

/// How much of its frame a window in front of the granted one covers (#13511).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Extent {
    /// The Notification Center overlay ([`is_display_overlay`]); whether it takes
    /// the mouse event is for [`crate::hit_test::check`] to say.
    Nothing,
    /// The Dock's own window: the [`DOCK_BAND`] edge bands.
    DockEdges,
    /// Any other window.
    Frame,
}

/// The [`Extent`] of `w` in front of `granted`, by its kernel-read owner (#13511).
///
/// Why: any app can open a window at [`DOCK_LAYER`], so the layer alone must
/// not shrink a cover to the Dock's edge bands.
/// What: [`Extent::DockEdges`] needs [`DOCK_LAYER`] and an owner that runs
/// exactly [`DOCK`]; [`Extent::Nothing`] needs [`is_display_overlay`]; every
/// other window, and one whose owner cannot be read, is [`Extent::Frame`].
/// Test: `dock_edges_need_the_system_dock_owner`,
/// `overlay_geometry_of_another_process_still_refuses_at_any_layer`.
pub fn extent(
    lister: &dyn WindowLister,
    displays: &[Display],
    granted: &WindowRecord,
    w: &WindowRecord,
) -> Extent {
    if w.layer == DOCK_LAYER && lister.executable(w.pid).is_ok_and(|path| path == DOCK) {
        Extent::DockEdges
    } else if is_display_overlay(lister, displays, granted, w) {
        Extent::Nothing
    } else {
        Extent::Frame
    }
}

/// The rectangles of `w` that take mouse events, as far as the list shows.
///
/// Why: the Dock owns one display-sized window at [`DOCK_LAYER`] that is
/// transparent except for the Dock itself, so taking it whole would refuse
/// every drag; its position and size are not in the list.
/// What: [`Extent::DockEdges`] is the [`DOCK_BAND`]-wide bands along the left,
/// right and bottom edges, where the Dock can sit or pop up;
/// [`Extent::Frame`] is the whole frame; [`Extent::Nothing`] is no rectangle.
/// Test: `dock_window_covers_only_its_edge_bands`.
fn cover_rects(w: &WindowRecord, extent: Extent) -> Vec<WindowRecord> {
    match extent {
        Extent::Nothing => return Vec::new(),
        Extent::Frame => return vec![*w],
        Extent::DockEdges => {}
    }
    let band = |x: f64, y: f64, width: f64, height: f64| WindowRecord {
        x,
        y,
        width,
        height,
        ..*w
    };
    vec![
        band(w.x, w.y, DOCK_BAND, w.height),
        band(w.x + w.width - DOCK_BAND, w.y, DOCK_BAND, w.height),
        band(w.x, w.y + w.height - DOCK_BAND, w.width, DOCK_BAND),
    ]
}

/// True when the segment `a`-`b` meets the closed rectangle of `w`.
///
/// What: Liang-Barsky clipping; a non-finite bound counts as touching (fail
/// closed).
fn touches(w: &WindowRecord, a: (f64, f64), b: (f64, f64)) -> bool {
    if ![w.x, w.y, w.width, w.height].iter().all(|v| v.is_finite()) {
        return true;
    }
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0_f64, 1.0_f64);
    for (p, q) in [
        (-dx, a.0 - w.x),
        (dx, w.x + w.width - a.0),
        (-dy, a.1 - w.y),
        (dy, w.y + w.height - a.1),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return false;
            }
        } else if p < 0.0 {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
    }
    t0 <= t1
}

/// Refuse unless the granted window is on top along the whole drag path.
///
/// What: `points` are window-local capture pixels (already inside `frame`).
/// They map to desktop points as `bounds.origin + p * bounds.size / frame`.
/// Refuses [`REFUSAL`] when `window_id` is not listed, is listed more than
/// once or under another pid, or any window listed before it touches the
/// path between consecutive points ([`cover_rects`] of that window). Refuses [`UNAVAILABLE`] when the x and y
/// scales differ by more than [`SCALE_TOLERANCE`].
/// Postcondition: `Ok` means no window in front of the granted one meets the
/// mapped path; the value is the audit record. Every window covers its frame here.
/// Test: `covered_path_is_refused_and_clear_path_admitted`,
/// `granted_window_must_be_listed_once_under_its_pid`,
/// `capture_and_bounds_must_share_one_scale`.
pub fn on_top(
    windows: &[WindowRecord],
    pid: u32,
    window_id: u64,
    frame: Frame,
    points: &[(f64, f64)],
) -> Result<Value, Refusal> {
    on_top_with(
        windows,
        pid,
        window_id,
        frame,
        points,
        &|_: &WindowRecord| false,
        &|_: &WindowRecord, _: &WindowRecord| Extent::Frame,
    )
}

/// [`on_top`], naming a cover made only of system notifications (#11813).
///
/// What: the same checks; when every window that covers the path is one
/// `notification` accepts, the refusal is [`NOTIFICATION`] and tells the
/// agent an operator must dismiss it if it does not clear. Any other cover
/// refuses [`REFUSAL`], naming the first such window. `notification` is
/// asked about covering windows only. #13511: `extent(granted, window)`
/// ([`extent`]) says how much of a window in front covers.
/// Postcondition: as [`on_top`]; `notification` never turns a cover into
/// `Ok`; only `extent` removes a window from the covers.
/// Test: `notification_cover_refuses_with_its_own_code`,
/// `overlay_is_skipped_by_both_gates_and_nothing_else_is`.
pub fn on_top_with(
    windows: &[WindowRecord],
    pid: u32,
    window_id: u64,
    frame: Frame,
    points: &[(f64, f64)],
    notification: &dyn Fn(&WindowRecord) -> bool,
    extent: &dyn Fn(&WindowRecord, &WindowRecord) -> Extent,
) -> Result<Value, Refusal> {
    let (rank, granted) = granted_rank(windows, pid, window_id)?;
    let path = desktop_path(granted, frame, points)?;
    let segments: Vec<((f64, f64), (f64, f64))> = match path.as_slice() {
        [one] => vec![(*one, *one)],
        many => many.windows(2).map(|s| (s[0], s[1])).collect(),
    };
    let covers: Vec<&WindowRecord> = windows[..rank]
        .iter()
        .filter(|w| {
            cover_rects(w, extent(granted, w))
                .iter()
                .any(|r| segments.iter().any(|(a, b)| touches(r, *a, *b)))
        })
        .collect();
    refuse_covers(&covers, notification, "on the drag path")?;
    Ok(json!({"windows_in_front": rank, "layer": granted.layer}))
}

/// The desktop points of `points`, window-local capture pixels of `granted`.
///
/// Refuses [`UNAVAILABLE`] when the x and y scales are unusable or differ by
/// more than [`SCALE_TOLERANCE`].
/// Test: `capture_and_bounds_must_share_one_scale`.
pub(crate) fn desktop_path(
    granted: &WindowRecord,
    frame: Frame,
    points: &[(f64, f64)],
) -> Result<Vec<(f64, f64)>, Refusal> {
    let (sx, sy) = (granted.width / frame.width, granted.height / frame.height);
    let scaled = sx.is_finite() && sy.is_finite() && sx > 0.0 && sy > 0.0;
    if !scaled || (sx - sy).abs() > SCALE_TOLERANCE * sx.max(sy) {
        return Err((
            UNAVAILABLE,
            "the window's capture and its on-screen bounds do not match".into(),
        ));
    }
    Ok(points
        .iter()
        .map(|(x, y)| (granted.x + x * sx, granted.y + y * sy))
        .collect())
}

/// Refuse unless no window in front of the granted one overlaps its frame (#13163).
///
/// Why: an element scroll is a wheel event at the element's screen point,
/// which the broker cannot see; a window over any part of the granted one
/// could take it (threat T14).
/// What: the [`on_top_with`] listing checks, then [`REFUSAL`] (or
/// [`NOTIFICATION`] for a cover made only of banners) when any window listed
/// before the granted one has a [`cover_rects`] rectangle whose interior
/// overlaps the granted window's on-screen bounds; a shared edge is not an
/// overlap, and a non-finite bound is (fail closed). #13511: `extent` as in
/// [`on_top_with`].
/// Postcondition: `Ok` means no rectangle that `extent` gives a window in
/// front of the granted one overlaps it.
/// Test: `window_clear_refuses_any_overlap_of_the_granted_frame`,
/// `overlay_is_skipped_by_both_gates_and_nothing_else_is`.
pub fn window_clear(
    windows: &[WindowRecord],
    pid: u32,
    window_id: u64,
    notification: &dyn Fn(&WindowRecord) -> bool,
    extent: &dyn Fn(&WindowRecord, &WindowRecord) -> Extent,
) -> Result<Value, Refusal> {
    let (rank, granted) = granted_rank(windows, pid, window_id)?;
    let overlaps = |r: &WindowRecord| {
        let finite = [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite());
        !finite
            || (r.x < granted.x + granted.width
                && granted.x < r.x + r.width
                && r.y < granted.y + granted.height
                && granted.y < r.y + r.height)
    };
    let covers: Vec<&WindowRecord> = windows[..rank]
        .iter()
        .filter(|w| cover_rects(w, extent(granted, w)).iter().any(overlaps))
        .collect();
    refuse_covers(&covers, notification, "over its frame")?;
    Ok(json!({"windows_in_front": rank, "layer": granted.layer}))
}

/// The most windows [`order_report`] lists.
pub const ORDER_REPORT_MAX: usize = 32;

/// The window order in front of `window_id`, for an audit line (#13511).
///
/// Why: cua-driver refuses `invoke_menu` with `menu_path_unavailable` when
/// the target window does not become key and frontmost; the refusal does not
/// say which window stayed in front.
/// What: `in_front` lists `window_id`, `pid`, `layer` and bounds of every
/// window listed before `window_id` (every window when it is not listed), at
/// most [`ORDER_REPORT_MAX`]; `target_listed` says whether it was found;
/// `front_normal` names the first layer-0 window, the window server's
/// frontmost app window. No title or content is read.
/// Test: `order_report_lists_the_windows_in_front_without_titles`,
/// `menu_unavailable_refusal_records_the_window_order`.
pub fn order_report(windows: &[WindowRecord], window_id: u64) -> Value {
    let rank = windows.iter().position(|w| w.window_id == window_id);
    let in_front: Vec<Value> = windows[..rank.unwrap_or(windows.len())]
        .iter()
        .take(ORDER_REPORT_MAX)
        .map(|w| {
            json!({"window_id": w.window_id, "pid": w.pid, "layer": w.layer,
                "x": w.x, "y": w.y, "width": w.width, "height": w.height})
        })
        .collect();
    let front_normal = windows
        .iter()
        .find(|w| w.layer == 0)
        .map(|w| json!({"window_id": w.window_id, "pid": w.pid}));
    json!({"target_listed": rank.is_some(), "in_front": in_front, "front_normal": front_normal})
}

/// The front-to-back rank and record of `window_id`, listed once under `pid`.
pub(crate) fn granted_rank(
    windows: &[WindowRecord],
    pid: u32,
    window_id: u64,
) -> Result<(usize, &WindowRecord), Refusal> {
    let mut named = windows
        .iter()
        .enumerate()
        .filter(|(_, w)| w.window_id == window_id);
    let Some((rank, granted)) = named.next() else {
        return Err((
            REFUSAL,
            format!("window {window_id} is not on screen; focus it and look again"),
        ));
    };
    if named.next().is_some() || granted.pid != pid {
        return Err((
            REFUSAL,
            format!("window {window_id} is not one window of the granted pid {pid}"),
        ));
    }
    Ok((rank, granted))
}

/// [`REFUSAL`] for an ordinary cover, [`NOTIFICATION`] when only banners cover.
pub(crate) fn refuse_covers(
    covers: &[&WindowRecord],
    notification: &dyn Fn(&WindowRecord) -> bool,
    place: &str,
) -> Result<(), Refusal> {
    // #11813: a banner cannot be cleared by focusing; any other cover can.
    if let Some(w) = covers.iter().find(|w| !notification(w)) {
        return Err((
            REFUSAL,
            format!(
                "window {} of pid {} (layer {}) is in front of the granted window {place}; \
                 focus the granted window first",
                w.window_id, w.pid, w.layer
            ),
        ));
    }
    if let Some(w) = covers.first() {
        return Err((
            NOTIFICATION,
            format!(
                "window {} of pid {} (layer {}) is a system notification in front of the granted \
                 window {place}; focusing the granted window does not move it; if it does \
                 not clear by itself, an operator must dismiss the notification",
                w.window_id, w.pid, w.layer
            ),
        ));
    }
    Ok(())
}

/// The CoreGraphics reader; off macOS every read fails (fail closed).
#[cfg(not(target_os = "macos"))]
mod cg {
    pub fn on_screen() -> Result<Vec<super::WindowRecord>, String> {
        Err("the window order is read on macOS only".into())
    }

    pub fn executable(pid: u32) -> Result<String, String> {
        Err(format!("pid {pid}: the executable is read on macOS only"))
    }
}

#[cfg(target_os = "macos")]
mod cg {
    use std::ffi::c_void;

    use super::WindowRecord;

    type CFTypeRef = *const c_void;

    #[repr(C)]
    #[derive(Default)]
    struct CGRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    /// `kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements`.
    const ON_SCREEN: u32 = 1 | 1 << 4;
    /// `kCFNumberSInt64Type`.
    const SINT64: isize = 4;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFArrayGetCount(array: CFTypeRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
        fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
        fn CFNumberGetValue(number: CFTypeRef, kind: isize, out: *mut c_void) -> u8;
        fn CFGetTypeID(value: CFTypeRef) -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFRelease(value: CFTypeRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGWindowListCopyWindowInfo(option: u32, relative_to: u32) -> CFTypeRef;
        fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut CGRect) -> bool;
        static kCGWindowNumber: CFTypeRef;
        static kCGWindowOwnerPID: CFTypeRef;
        static kCGWindowLayer: CFTypeRef;
        static kCGWindowBounds: CFTypeRef;
    }

    /// Releases the copied window list.
    struct Owned(CFTypeRef);

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: `self.0` is the non-null result of a Copy function, released once.
            unsafe { CFRelease(self.0) }
        }
    }

    /// The integer under `key` of `dict`, when it is a CFNumber.
    ///
    /// # Safety
    /// `dict` is a live CFDictionary and `key` a live CFString.
    unsafe fn int(dict: CFTypeRef, key: CFTypeRef) -> Option<i64> {
        // SAFETY: the caller's contract; the value is type-checked before use.
        unsafe {
            let value = CFDictionaryGetValue(dict, key);
            if value.is_null() || CFGetTypeID(value) != CFNumberGetTypeID() {
                return None;
            }
            let mut out = 0_i64;
            (CFNumberGetValue(value, SINT64, std::ptr::addr_of_mut!(out).cast()) != 0)
                .then_some(out)
        }
    }

    /// One window record; `None` when a field is missing or malformed.
    ///
    /// # Safety
    /// `dict` is a live CFDictionary from the window list.
    unsafe fn record(dict: CFTypeRef) -> Option<WindowRecord> {
        // SAFETY: the caller's contract; the keys are CoreGraphics constants.
        unsafe {
            let window_id = u64::try_from(int(dict, kCGWindowNumber)?).ok()?;
            let pid = u32::try_from(int(dict, kCGWindowOwnerPID)?).ok()?;
            let layer = int(dict, kCGWindowLayer)?;
            let bounds = CFDictionaryGetValue(dict, kCGWindowBounds);
            if bounds.is_null() || CFGetTypeID(bounds) != CFDictionaryGetTypeID() {
                return None;
            }
            let mut r = CGRect::default();
            if !CGRectMakeWithDictionaryRepresentation(bounds, &mut r) {
                return None;
            }
            Some(WindowRecord {
                window_id,
                pid,
                layer,
                x: r.x,
                y: r.y,
                width: r.width,
                height: r.height,
            })
        }
    }

    /// Every on-screen window, front to back; any malformed record fails the read.
    pub fn on_screen() -> Result<Vec<WindowRecord>, String> {
        // SAFETY: a Copy call; a null result is checked before use and the
        // array is released by `Owned` after every element is read.
        unsafe {
            let list = CGWindowListCopyWindowInfo(ON_SCREEN, 0);
            if list.is_null() {
                return Err("the window server returned no window list".into());
            }
            let list = Owned(list);
            if CFGetTypeID(list.0) != CFArrayGetTypeID() {
                return Err("the window list is not an array".into());
            }
            let count = CFArrayGetCount(list.0);
            let mut out = Vec::with_capacity(usize::try_from(count).unwrap_or(0));
            for i in 0..count {
                let dict = CFArrayGetValueAtIndex(list.0, i);
                if dict.is_null() || CFGetTypeID(dict) != CFDictionaryGetTypeID() {
                    return Err(format!("window record {i} is not a dictionary"));
                }
                out.push(record(dict).ok_or_else(|| format!("window record {i} is malformed"))?);
            }
            Ok(out)
        }
    }

    /// The kernel's path of the executable `pid` runs (`proc_pidpath`, #11813).
    pub fn executable(pid: u32) -> Result<String, String> {
        let id = i32::try_from(pid).map_err(|_| format!("pid {pid} out of range"))?;
        // `PROC_PIDPATHINFO_MAXSIZE`.
        let mut buf = vec![0_u8; 4096];
        let size = u32::try_from(buf.len()).map_err(|_| "path buffer size".to_owned())?;
        // SAFETY: `buf` is `size` bytes of writable memory owned here.
        let got = unsafe { libc::proc_pidpath(id, buf.as_mut_ptr().cast(), size) };
        let len = usize::try_from(got)
            .ok()
            .filter(|n| *n > 0 && *n <= buf.len())
            .ok_or_else(|| format!("pid {pid}: no executable path"))?;
        buf.truncate(len);
        String::from_utf8(buf).map_err(|_| format!("pid {pid}: the executable path is not UTF-8"))
    }
}
