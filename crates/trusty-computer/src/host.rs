//! Facts the broker reads from macOS itself: the display list (#13161) and
//! its own Event Synthesizing permission (#13162).
//!
//! Why: cua-driver 0.23.2's `get_screen_size` reports the main display only,
//! and the bounded daemon runs with `display: false`, so an agent cannot learn
//! the geometry of every display through the daemon. The broker reads it from
//! public CoreGraphics calls that need no TCC permission and show no content.
//! What: [`HostProbe`] is the seam; [`SystemHost`] is the CoreGraphics reader
//! (fail closed off macOS). [`DISPLAYS_TOOL`] is a broker tool with its own
//! FILTER row ([`crate::policy::BROKER_RULES`]) that takes no argument; the
//! operator names it in the grant. [`displays_reply`] turns a read into the
//! agent's answer: each display's id, origin and size in desktop points, its
//! size in backing pixels, and its scale factor.
//! #13162: [`HostProbe::post_event_access`] is `CGPreflightPostEventAccess`,
//! a status read that never shows a prompt; the request API is never linked.
//! Test: `tests/displays.rs`, `tests/permissions.rs`.

use serde_json::{Value, json};

/// The broker tool an operator grants and an agent calls for the display list.
pub const DISPLAYS_TOOL: &str = "list_displays";
/// The most displays the broker reads (macOS supports far fewer at once).
pub const MAX_DISPLAYS: usize = 16;

/// One active display as CoreGraphics reports it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Display {
    /// The CoreGraphics display id.
    pub id: u32,
    /// True for the main display (the one holding the menu bar).
    pub main: bool,
    /// Origin in desktop points, top-left of the main display is (0, 0).
    pub x: f64,
    pub y: f64,
    /// Size in desktop points.
    pub width: f64,
    pub height: f64,
    /// Size of the current mode in backing pixels.
    pub pixel_width: u64,
    pub pixel_height: u64,
}

impl Display {
    /// Backing pixels per point; `None` when the width is not positive.
    pub fn scale_factor(&self) -> Option<f64> {
        (self.width > 0.0).then(|| self.pixel_width as f64 / self.width)
    }
}

/// Reads host facts; tests pass a fake.
pub trait HostProbe: Send + Sync {
    /// Every active display, the main one included.
    fn displays(&self) -> Result<Vec<Display>, String>;
    /// This process's Event Synthesizing (post-event) permission; `None` when
    /// it cannot be read. Never prompts (#13162).
    fn post_event_access(&self) -> Option<bool>;
}

/// The CoreGraphics reader.
#[derive(Debug, Default)]
pub struct SystemHost;

impl HostProbe for SystemHost {
    fn displays(&self) -> Result<Vec<Display>, String> {
        cg::displays()
    }

    fn post_event_access(&self) -> Option<bool> {
        cg::post_event_access()
    }
}

/// The reply to a [`DISPLAYS_TOOL`] call.
///
/// What: refuses `display_info_unavailable` when the read fails, lists no
/// display or lists a display with a non-positive or non-finite size;
/// otherwise answers `{"displays": [...], "count": n}` in the driver's result
/// shape (one text part plus `structuredContent`).
/// Postcondition: an `ok` reply lists every display of the read, each with a
/// positive finite size and scale factor.
/// Test: `displays_reply_maps_each_display`, `displays_reply_refuses_a_bad_read`.
pub fn displays_reply(read: Result<Vec<Display>, String>) -> Value {
    let unavailable =
        |detail: &str| json!({"ok": false, "code": "display_info_unavailable", "error": detail});
    let displays = match read {
        Ok(d) if !d.is_empty() => d,
        Ok(_) => return unavailable("no active display was listed"),
        Err(e) => return unavailable(&e),
    };
    let mut rows = Vec::with_capacity(displays.len());
    for d in &displays {
        let sane = [d.x, d.y, d.width, d.height].iter().all(|v| v.is_finite())
            && d.width > 0.0
            && d.height > 0.0;
        let Some(scale) = d
            .scale_factor()
            .filter(|s| sane && s.is_finite() && *s > 0.0)
        else {
            return unavailable(&format!("display {} reported no usable size", d.id));
        };
        rows.push(
            json!({"display_id": d.id, "main": d.main, "x": d.x, "y": d.y,
            "width": d.width, "height": d.height, "pixel_width": d.pixel_width,
            "pixel_height": d.pixel_height, "scale_factor": scale}),
        );
    }
    let sc = json!({"displays": rows, "count": rows.len()});
    json!({"ok": true, "result": {"content": [{"type": "text", "text": sc.to_string()}],
        "structuredContent": sc}})
}

/// Off macOS every read fails (fail closed).
#[cfg(not(target_os = "macos"))]
mod cg {
    pub fn displays() -> Result<Vec<super::Display>, String> {
        Err("displays are read on macOS only".into())
    }

    pub fn post_event_access() -> Option<bool> {
        None
    }
}

#[cfg(target_os = "macos")]
mod cg {
    use std::ffi::c_void;

    use super::{Display, MAX_DISPLAYS};

    #[repr(C)]
    struct CGRect {
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGGetActiveDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayBounds(display: u32) -> CGRect;
        fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
        fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
        fn CGDisplayModeGetPixelHeight(mode: *const c_void) -> usize;
        fn CGDisplayModeRelease(mode: *const c_void);
        // #13162: the preflight only; CGRequestPostEventAccess would prompt.
        fn CGPreflightPostEventAccess() -> bool;
    }

    /// This process's post-event permission, read without a prompt.
    pub fn post_event_access() -> Option<bool> {
        // SAFETY: no argument; a status read of this process's TCC record.
        Some(unsafe { CGPreflightPostEventAccess() })
    }

    /// Every active display; any display without a readable mode fails the read.
    pub fn displays() -> Result<Vec<Display>, String> {
        let mut ids = [0_u32; MAX_DISPLAYS];
        let mut count = 0_u32;
        // SAFETY: `ids` holds MAX_DISPLAYS slots and `count` is a live u32.
        let err =
            unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
        if err != 0 {
            return Err(format!("CGGetActiveDisplayList failed: {err}"));
        }
        let count = (count as usize).min(MAX_DISPLAYS);
        // SAFETY: no argument; returns 0 when there is no main display.
        let main = unsafe { CGMainDisplayID() };
        let mut out = Vec::with_capacity(count);
        for &id in &ids[..count] {
            // SAFETY: `id` came from the active display list; a stale id
            // yields a null mode or a zero rect, both checked below.
            let (bounds, mode) = unsafe { (CGDisplayBounds(id), CGDisplayCopyDisplayMode(id)) };
            if mode.is_null() {
                return Err(format!("display {id} has no current mode"));
            }
            // SAFETY: `mode` is the non-null result of a Copy call, released once.
            let (pw, ph) = unsafe {
                let size = (
                    CGDisplayModeGetPixelWidth(mode),
                    CGDisplayModeGetPixelHeight(mode),
                );
                CGDisplayModeRelease(mode);
                size
            };
            out.push(Display {
                id,
                main: id == main,
                x: bounds.x,
                y: bounds.y,
                width: bounds.width,
                height: bounds.height,
                pixel_width: pw as u64,
                pixel_height: ph as u64,
            });
        }
        Ok(out)
    }
}
