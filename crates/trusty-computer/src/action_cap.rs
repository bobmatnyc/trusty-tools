//! The per-grant action cap: which calls count and the default limit.
//!
//! Why: an agent that loops can drive a granted app far past what the operator
//! meant; a hard count per grant stops it without a human watching (#12941).
//! What: [`DEFAULT_MAX_ACTIONS`] is the cap a grant gets when the operator sets
//! none; [`is_counted`] is the one place that says which tools use it up.
//! Read-only tools stay uncounted, so an agent at its cap can still look.
//! Every other tool counts, so a tool added later is capped until it is listed
//! here as read-only.
//! Test: `counted_set_is_the_mutating_tools`, `tests/action_cap.rs`.

/// Counted actions a grant allows when the operator sets no `--max-actions`.
///
/// Provisional (#12941): a judgement of about one action per 9 s over the
/// 30-minute default TTL, not derived from audit data.
pub const DEFAULT_MAX_ACTIONS: u32 = 200;

/// Tools that observe and never change the desktop; every other tool is counted.
const UNCOUNTED_TOOLS: [&str; 12] = [
    "list_apps",
    "list_windows",
    "get_window_state",
    "verify_state",
    "get_screen_size",
    "get_session",
    "list_sessions",
    "check_permissions",
    crate::screenshot::SCREENSHOT_TOOL,
    crate::clipboard::READ_TOOL,
    // #13161: display geometry only.
    crate::host::DISPLAYS_TOOL,
    // #13164: an image read, as screenshot_window.
    crate::zoom::ZOOM_TOOL,
];

/// True when a call to `tool` uses up one action of the grant's cap.
pub fn is_counted(tool: &str) -> bool {
    !UNCOUNTED_TOOLS.contains(&tool)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counted_set_is_the_mutating_tools() {
        for tool in [
            "click",
            "double_click",
            "right_click",
            "scroll",
            "type_text",
            "press_key",
            "hotkey",
            "set_value",
            "launch_app",
            "invoke_menu",
            crate::pointer::CLICK_AT_TOOL,
            crate::pointer::DRAG_TOOL,
            crate::window_mgmt::FOCUS_TOOL,
            crate::window_mgmt::MOVE_TOOL,
            crate::window_mgmt::RESIZE_TOOL,
            crate::clipboard::WRITE_TOOL,
            crate::app_quit::QUIT_TOOL,
            crate::paste::PASTE_TOOL,
        ] {
            assert!(is_counted(tool), "{tool} must count");
        }
        for tool in UNCOUNTED_TOOLS {
            assert!(!is_counted(tool), "{tool} must not count");
        }
    }
}
