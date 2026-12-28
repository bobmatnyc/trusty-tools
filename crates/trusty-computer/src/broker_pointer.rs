//! The event-time bounds gate of the coordinate tools (#11696 Phase A).
//!
//! Why: a window can shrink, close or change between the frame an agent saw
//! and the event it asks for; a check against an old frame would let a click
//! land outside the window the operator delegated.
//! What: [`Inner::pointer_bounds`] reads the granted window's frame from the
//! daemon as the last step before the `forward` audit line and the driver
//! call, keeps the broker's snapshot of that window in step with the
//! daemon's (the read replaces the daemon's element cache), and refuses any
//! point outside the frame. A drag then passes the window-on-top gate
//! ([`window_order::on_top`], #11756) on the window order read right after;
//! a cover made only of system notifications refuses
//! [`window_order::NOTIFICATION`] (#11813), which the broker re-checks.
//! A click reads no window order: it is posted to the pid, not to the screen.
//! #13163: an element scroll passes [`Inner::scroll_clear`] over the whole frame.
//! #13511: both gates skip the display-sized Notification Center overlay and
//! take the Dock's window as its edge bands ([`window_order::extent`]), then ask
//! macOS which window takes the mouse event ([`hit_test::check`]);
//! [`Inner::menu_refusal_order`] records the window order of a menu the
//! driver could not front.
//! Test: `click_at_outside_the_current_frame_is_refused`,
//! `shrunk_window_refuses_a_point_valid_in_the_agents_view`,
//! `covered_drag_is_refused_before_the_driver`,
//! `notification_that_persists_is_refused_for_an_operator`,
//! `full_display_notification_overlay_admits_the_drag`.

use serde_json::{Map, Value, json};

use crate::broker::Inner;
use crate::hit_test;
use crate::launcher::Launcher;
use crate::manifest::LeaseScope;
use crate::pointer::{self, Refusal};
use crate::screenshot;
use crate::window_order::{self, WindowRecord};

/// The driver's refusal code of a menu whose window did not become key and frontmost (#13511).
pub const MENU_UNAVAILABLE: &str = "menu_path_unavailable";

impl<L: Launcher> Inner<L> {
    /// Check every point of a coordinate call against the window's frame now.
    ///
    /// Postcondition: `Ok(frame)` only when the daemon proved the granted
    /// window's frame on this call and every point of `args` lies inside it,
    /// and, for a drag or a coordinate scroll, no window in front of it covers
    /// the path (#11756); the Notification Center overlay does not count and
    /// the Dock counts at its edge bands only, and macOS named the granted
    /// window as the receiver at every sampled point ([`hit_test`], #13511);
    /// the returned JSON is that frame, for the audit.
    /// Test: `click_at_outside_the_current_frame_is_refused`,
    /// `frame_read_failure_refuses_the_input`,
    /// `covered_drag_is_refused_before_the_driver`.
    pub(crate) fn pointer_bounds(
        &mut self,
        tool: &str,
        args: &Map<String, Value>,
        scope: LeaseScope,
    ) -> Result<Value, Refusal> {
        let request = pointer::frame_args(scope.pid, scope.window_id);
        let (mut reply, _) = self.drive(pointer::FRAME_TOOL, &request, scope);
        let key = (scope.pid, scope.window_id);
        if reply["ok"] != json!(true) {
            self.snaps.remove(&key);
            return Err((
                "frame_unavailable",
                "the window frame could not be read".into(),
            ));
        }
        screenshot::strip_images(&mut reply["result"]);
        let frame = pointer::frame(&reply["result"], scope.window_id);
        self.sync_snap(key, &reply["result"]);
        let frame = frame?;
        let points = pointer::points(tool, args);
        pointer::within(frame, &points)?;
        let mut audit = json!({"width": frame.width, "height": frame.height});
        // #13163: a coordinate scroll is checked as a drag is.
        if pointer::needs_on_top(tool) {
            // #13511: an unreadable display list exempts no window (fail closed).
            let displays = self.host.displays().unwrap_or_default();
            // #11756: read last, so the order checked is the one the drag meets.
            let windows = self
                .windows
                .on_screen()
                .map_err(|e| (window_order::UNAVAILABLE, e))?;
            // #11813: name a banner cover; it refuses all the same.
            let lister = &*self.windows;
            let banner = |w: &WindowRecord| window_order::is_notification(lister, w);
            let extent =
                |g: &WindowRecord, w: &WindowRecord| window_order::extent(lister, &displays, g, w);
            let mut order = window_order::on_top_with(
                &windows,
                scope.pid,
                scope.window_id,
                frame,
                &points,
                &banner,
                &extent,
            )?;
            // #13511: asked last; the window order does not say who takes the event.
            let (_, granted) = window_order::granted_rank(&windows, scope.pid, scope.window_id)?;
            let path = hit_test::along(&window_order::desktop_path(granted, frame, &points)?)?;
            let hits = &*self.hits;
            order["hit_points"] = json!(hit_test::check(
                hits,
                &windows,
                scope.window_id,
                &path,
                &banner,
                &|| lister.on_screen(),
            )?);
            audit["on_top"] = order;
        }
        Ok(audit)
    }

    /// #13163 (T14): an element scroll needs nothing in front of the granted window.
    ///
    /// Postcondition: `Ok` only when the window order lists the granted window
    /// once under its pid and no window in front of it, other than the
    /// Notification Center overlay (#13511), overlaps its frame, and macOS
    /// named the granted window at every point of a grid over it ([`hit_test`]).
    /// Test: `covered_element_scroll_is_refused_before_the_driver`,
    /// `full_display_notification_overlay_admits_the_element_scroll`.
    pub(crate) fn scroll_clear(&self, scope: LeaseScope) -> Result<Value, Refusal> {
        // #13511: an unreadable display list exempts no window (fail closed).
        let displays = self.host.displays().unwrap_or_default();
        let windows = self
            .windows
            .on_screen()
            .map_err(|e| (window_order::UNAVAILABLE, e))?;
        let lister = &*self.windows;
        let banner = |w: &WindowRecord| window_order::is_notification(lister, w);
        let extent =
            |g: &WindowRecord, w: &WindowRecord| window_order::extent(lister, &displays, g, w);
        let mut order =
            window_order::window_clear(&windows, scope.pid, scope.window_id, &banner, &extent)?;
        // #13511: as for a drag, over the whole window: the scroll's point is not known.
        let (_, granted) = window_order::granted_rank(&windows, scope.pid, scope.window_id)?;
        let points = hit_test::over(granted, &displays)?;
        let hits = &*self.hits;
        order["hit_points"] = json!(hit_test::check(
            hits,
            &windows,
            scope.window_id,
            &points,
            &banner,
            &|| lister.on_screen(),
        )?);
        Ok(order)
    }

    /// The window order to audit with a driver menu refusal (#13511).
    ///
    /// Why: the driver refuses [`MENU_UNAVAILABLE`] when the target window
    /// does not become key and frontmost; the next live failure must show
    /// which windows were in front of it.
    /// What: `None` unless `reply` carries the driver refusal code
    /// [`MENU_UNAVAILABLE`]; else [`window_order::order_report`] of a fresh
    /// window list, or `{"error": ...}` when the list cannot be read. The
    /// refusal itself is unchanged.
    /// Test: `menu_unavailable_refusal_records_the_window_order`.
    pub(crate) fn menu_refusal_order(&self, reply: &Value, scope: LeaseScope) -> Option<Value> {
        let code = reply.pointer("/result/structuredContent/refusal/code")?;
        if code.as_str() != Some(MENU_UNAVAILABLE) {
            return None;
        }
        Some(match self.windows.on_screen() {
            Ok(windows) => window_order::order_report(&windows, scope.window_id),
            Err(e) => json!({"error": e}),
        })
    }
}
