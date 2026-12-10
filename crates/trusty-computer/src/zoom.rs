//! The region zoom: a cropped image of the granted window only (#13164).
//!
//! Why: a full-window screenshot spends tokens on the whole window and loses
//! detail on small targets. cua-driver 0.23.2 has `zoom`, a JPEG crop of a
//! window region, but it carries no AX tree, so the broker cannot vouch for
//! its pixels from the zoom reply alone.
//! What: [`ZOOM_TOOL`] is a broker tool with its own FILTER row
//! ([`crate::policy::BROKER_RULES`]) checked by [`zoom_args`]; the operator
//! names it in the grant. The broker drives it as [`DRIVER_TOOL`] between two
//! reads of the window (`broker_zoom.rs`): each read must pass
//! [`crate::screenshot::vouch`], the same refusals as a screenshot (complete
//! tree, no password field, proven capture), and the first read's frame must
//! hold the region ([`within`]). [`image`] reduces the zoom reply to one image.
//! The driver tool row stays DENY: only this path reaches it.
//! Test: `tests/zoom.rs`.

use serde_json::{Map, Value, json};

use crate::pointer::Frame;
use crate::policy::{PolicyError, Scope};
use crate::screenshot::{Refusal, one_image};

/// The broker tool an operator grants and an agent calls.
pub const ZOOM_TOOL: &str = "zoom_window";
/// The daemon tool the crop is taken with.
pub const DRIVER_TOOL: &str = "zoom";
/// The region corners, in the order the driver takes them.
pub const CORNERS: [&str; 4] = ["x1", "y1", "x2", "y2"];

fn bad(code: &'static str, detail: impl Into<String>) -> PolicyError {
    PolicyError {
        code,
        detail: detail.into(),
    }
}

/// FILTER check of [`ZOOM_TOOL`]: exactly `pid`, an integer `window_id` and
/// the four corners, each a finite number of at least 0, with `x2 > x1` and
/// `y2 > y1`.
///
/// Test: `zoom_args_are_checked`.
pub fn zoom_args(args: &Map<String, Value>, _: &Scope) -> Result<(), PolicyError> {
    if !args.get("window_id").is_some_and(Value::is_u64) {
        return Err(bad(
            "window_required",
            "a zoom must name an integer window_id",
        ));
    }
    let known = |k: &str| matches!(k, "pid" | "window_id") || CORNERS.contains(&k);
    if let Some(extra) = args.keys().find(|k| !known(k)) {
        return Err(bad("zoom_arg", format!("{extra} is not allowed")));
    }
    let mut c = [0.0_f64; 4];
    for (slot, key) in c.iter_mut().zip(CORNERS) {
        *slot = args
            .get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v >= 0.0)
            .ok_or_else(|| {
                bad(
                    "bad_region",
                    format!("{key} must be a number of at least 0"),
                )
            })?;
    }
    if c[2] <= c[0] || c[3] <= c[1] {
        return Err(bad("bad_region", "x2 must exceed x1 and y2 must exceed y1"));
    }
    Ok(())
}

/// The corners of a checked call, `[x1, y1, x2, y2]`; a missing one is NaN.
pub fn region(args: &Map<String, Value>) -> [f64; 4] {
    CORNERS.map(|k| args.get(k).and_then(Value::as_f64).unwrap_or(f64::NAN))
}

/// Refuse `region_out_of_bounds` unless the region lies inside `frame`.
///
/// What: inside means `x2 <= width` and `y2 <= height` (the corners are
/// already at least 0); a NaN corner is outside.
/// Postcondition: `Ok` means the whole region is inside the frame.
/// Test: `region_within_admits_inside_and_refuses_beyond`.
pub fn within(region: [f64; 4], frame: Frame) -> Result<(), Refusal> {
    let [x1, y1, x2, y2] = region;
    let inside = x1 >= 0.0 && y1 >= 0.0 && x2 <= frame.width && y2 <= frame.height;
    if inside {
        return Ok(());
    }
    Err((
        "region_out_of_bounds",
        format!(
            "({x1}, {y1})-({x2}, {y2}) is not inside the granted window ({} x {}) as it is now",
            frame.width, frame.height
        ),
    ))
}

/// The daemon arguments: the agent's pid, window and corners, nothing else.
pub fn driver_args(args: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for key in ["pid", "window_id"].into_iter().chain(CORNERS) {
        out.insert(key.into(), args.get(key).cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

/// Reduce a daemon `zoom` result to one image of `window_id`.
///
/// What: [`one_image`]'s refusals; nothing of the driver's text is kept.
/// Postcondition: an `Ok` value holds `window_id`, `pid`, `mime_type`,
/// `region` and `image`.
/// Test: `zoom_image_keeps_one_image_only`.
pub fn image(result: &Value, pid: u32, window_id: u64, region: [f64; 4]) -> Result<Value, Refusal> {
    let (mime, data) = one_image(result)?;
    Ok(
        json!({"window_id": window_id, "pid": pid, "mime_type": mime,
        "region": {"x1": region[0], "y1": region[1], "x2": region[2], "y2": region[3]},
        "image": data}),
    )
}
