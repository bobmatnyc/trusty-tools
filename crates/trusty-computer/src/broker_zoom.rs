//! The broker side of `zoom_window` (#13164): read, zoom, read again.
//!
//! Why: the driver's `zoom` reply has pixels but no AX tree, so on its own it
//! cannot show that the region is free of a password field or that it lies
//! in the granted window.
//! What: [`Inner::zoom_window`] reads the granted window with a capture and
//! refuses unless [`screenshot::vouch`] accepts it and the region lies inside
//! its frame ([`zoom::within`]); then drives the daemon's `zoom` with
//! [`zoom::driver_args`]; then reads the window again and refuses unless the
//! second read is vouched for too, so a password field that appears while the
//! crop is taken is caught. Only then is the reply reduced by [`zoom::image`].
//! Each read keeps the broker's snapshot of the window in step with the
//! daemon's element cache, as the coordinate gate does.
//! Test: `zoom_inside_the_window_returns_one_image`,
//! `zoom_outside_the_window_is_refused_before_the_driver`,
//! `zoom_refused_when_a_password_field_shows`,
//! `zoom_refused_when_a_password_field_appears_during_the_crop`.

use serde_json::{Map, Value, json};

use crate::broker::{Inner, refusal};
use crate::journal::Outcome;
use crate::launcher::Launcher;
use crate::manifest::LeaseScope;
use crate::menu;
use crate::pointer::{self, Frame, Refusal};
use crate::redact::redact_reply;
use crate::screenshot;
use crate::zoom;

impl<L: Launcher> Inner<L> {
    /// Keep the broker's snapshot of `key` in step with a daemon read of it.
    ///
    /// Why: every `get_window_state` replaces the daemon's element cache for
    /// that window, so the broker's token set must follow (#11696).
    pub(crate) fn sync_snap(&mut self, key: (u32, u64), result: &Value) {
        if result["structuredContent"].is_object() {
            let (paths, _) = menu::allowed_paths(result);
            let red = redact_reply(result);
            self.snaps.insert(key, (red.tokens, red.fingerprint, paths));
        } else {
            self.snaps.remove(&key);
        }
    }

    /// One vouched capture read of the granted window; its frame on success.
    fn vouched_read(&mut self, scope: LeaseScope) -> Result<Frame, Refusal> {
        let request = pointer::frame_args(scope.pid, scope.window_id);
        let (reply, _) = self.drive(pointer::FRAME_TOOL, &request, scope);
        let key = (scope.pid, scope.window_id);
        if reply["ok"] != json!(true) {
            self.snaps.remove(&key);
            return Err((
                "screenshot_unavailable",
                "the window could not be read".into(),
            ));
        }
        let mut result = reply["result"].clone();
        screenshot::strip_images(&mut result);
        self.sync_snap(key, &result);
        screenshot::vouch(&reply["result"], scope.window_id)?;
        pointer::frame(&reply["result"], scope.window_id)
    }

    /// Run one checked `zoom_window` call; the image reply or a refusal.
    ///
    /// Postcondition: an `ok` reply holds one image of a region inside the
    /// granted window, taken between two reads that each passed
    /// [`screenshot::vouch`].
    pub(crate) fn zoom_window(
        &mut self,
        args: &Map<String, Value>,
        scope: LeaseScope,
    ) -> (Value, Outcome) {
        let region = zoom::region(args);
        let checked = self
            .vouched_read(scope)
            .and_then(|frame| zoom::within(region, frame));
        if let Err((code, detail)) = checked {
            return (refusal(code, &detail), Outcome::Known);
        }
        let (reply, outcome) = self.drive(zoom::DRIVER_TOOL, &zoom::driver_args(args), scope);
        if reply["ok"] != json!(true) {
            // #13164: a refused crop may still carry pixels; never forward them.
            let code = reply["code"].as_str().unwrap_or("driver_error");
            return (refusal(code, "the zoom did not complete"), outcome);
        }
        // #13164: the window as it is after the crop must pass the same refusals.
        if let Err((code, detail)) = self.vouched_read(scope) {
            return (refusal(code, &detail), outcome);
        }
        match zoom::image(&reply["result"], scope.pid, scope.window_id, region) {
            Ok(image) => (json!({"ok": true, "result": image}), outcome),
            Err((code, detail)) => (refusal(code, &detail), outcome),
        }
    }
}
