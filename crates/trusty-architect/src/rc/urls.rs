//! `rc_urls.py <session>`: the latest Remote Control URL logged for a
//! session (#12281).
//!
//! Why: the dashboard footer and the questions session link to each other,
//! and both need a session's current URL.
//! What: [`latest_url`] scans `relaunch.log` for lines
//! `<time> <session> rc: https://claude.ai/code/session_<alnum>+`, optional
//! trailing whitespace; the last match wins. The file is read as Python reads
//! it: undecodable bytes replaced, `\r\n` and `\r` ending lines.
//! Test: the `url_*` goldens in `tests/rc_parity.rs`.

use std::path::Path;

use crate::pystr::is_space;

/// The URL prefix; the id after it is one or more ASCII letters or digits.
const PREFIX: &str = "https://claude.ai/code/session_";

/// The newest logged URL for `session`, or `None` (no log, no entry).
pub fn latest_url(session: &str, log: &Path) -> Option<String> {
    let bytes = std::fs::read(log).ok()?;
    let text = String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    text.split('\n').rev().find_map(|l| url_of(l, session))
}

/// `^\S+ <session> rc: (URL)\s*$` against one line.
fn url_of(line: &str, session: &str) -> Option<String> {
    let line = line.trim_end_matches(is_space);
    let stamp = line.split(is_space).next()?;
    if stamp.is_empty() {
        return None;
    }
    let rest = line[stamp.len()..].strip_prefix(' ')?;
    let url = rest.strip_prefix(session)?.strip_prefix(" rc: ")?;
    let id = url.strip_prefix(PREFIX)?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())).then(|| url.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_matches_only_in_the_script_shape() {
        let u = "https://claude.ai/code/session_A1";
        assert_eq!(
            url_of(&format!("t s rc: {u} \x0b"), "s").as_deref(),
            Some(u)
        );
        assert_eq!(url_of(&format!("t\ts rc: {u}"), "s"), None);
        assert_eq!(url_of(&format!("t s rc: {u} x"), "s"), None);
        assert_eq!(url_of(&format!("t s.x rc: {u}"), "s"), None);
        assert_eq!(url_of("t s rc: https://claude.ai/code/session_", "s"), None);
        assert_eq!(url_of(&format!(" s rc: {u}"), "s"), None);
    }
}
