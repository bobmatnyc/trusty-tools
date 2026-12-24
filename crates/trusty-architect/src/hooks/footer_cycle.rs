//! The dashboard footer on every tenth non-owner il-block turn.
//!
//! Why: a reply that ends in a ` ```il ` block is exempt from the footer
//! check, so over a long run of poll and relay turns the owner never sees
//! the dashboard counts. The count lives in its own small file, never in
//! `turns.jsonl`: a sibling Stop hook writes that file, and the order of the
//! two hooks is not guaranteed.
//! What: [`advance`] reads `{"n": <int>}`, adds one and writes it back; on
//! the [`EVERY`]th turn it builds the footer line, writes 0 and returns
//! [`Step::Deliver`]. A missing file counts as 0. A corrupt one (unreadable,
//! not JSON, no integer `n`, `n` outside `0..EVERY`) counts as 0 with a
//! warning. A failed write is a warning and never delivers, so a stuck file
//! cannot deliver on every turn. A footer that cannot be built is the
//! caller's error and leaves the count where it was, so the next turn
//! retries. Nothing here panics or blocks.
//! Test: `tests/hooks_footer_cycle.rs`.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::hooks::HookError;
use crate::hooks::cli::shadow_dir;
use crate::hooks::live_writes::Writes;

/// The footer is delivered on every `EVERY`th non-owner il-block turn.
pub const EVERY: u64 = 10;

/// The state file, relative to the checkout, for live writes.
pub const STATE_REL: &str = "local/meta/footer-cycle.json";

/// What one counted turn settled.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Print nothing; the warning, if any, goes to stderr.
    Quiet(Option<String>),
    /// Deliver this footer line; the warning, if any, goes to stderr.
    Deliver(String, Option<String>),
}

/// Where the counter lives: [`STATE_REL`] under the checkout for live
/// writes, `meta/footer-cycle.json` under [`shadow_dir`] for the shadow.
pub fn state_path(checkout: &Path, writes: Writes) -> PathBuf {
    let base = match writes {
        Writes::Shadow => shadow_dir(checkout),
        Writes::Live => checkout.join("local"),
    };
    base.join("meta").join("footer-cycle.json")
}

/// The stored count, or 0 with a warning for a file that is not a count.
fn read(path: &Path) -> (u64, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (0, None),
        Err(e) => return (0, Some(corrupt(path, &e.to_string()))),
    };
    let n = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|v| v.get("n").and_then(Value::as_u64))
        .filter(|n| *n < EVERY);
    match n {
        Some(n) => (n, None),
        None => (0, Some(corrupt(path, "not a count"))),
    }
}

fn corrupt(path: &Path, why: &str) -> String {
    format!(
        "dash-footer-stop: {}: {why}; counter reset to 0",
        path.display()
    )
}

/// Writes `{"n": <n>}` through a temporary file and a rename.
fn write(path: &Path, n: u64) -> Result<(), String> {
    let fail =
        |e: std::io::Error| format!("dash-footer-stop: {}: cannot write: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(fail)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, format!("{{\"n\": {n}}}\n")).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(fail)
}

fn join(a: Option<String>, b: String) -> Option<String> {
    Some(match a {
        Some(a) => format!("{a}\n{b}"),
        None => b,
    })
}

/// Why: the owner asked to see the footer on every tenth non-owner il-block
/// turn, and the count must survive a context clear and a restart.
/// What: counts one turn in `path` and returns [`Step::Deliver`] with the
/// line `footer` builds on the [`EVERY`]th, after the count is reset to 0.
/// A write that fails is [`Step::Quiet`] with the warning.
/// Test: `the_footer_is_delivered_on_every_tenth_non_owner_il_turn`,
/// `a_corrupt_counter_resets_to_zero_and_never_blocks`,
/// `a_missing_counter_starts_at_zero`,
/// `a_footer_error_on_the_tenth_turn_fails_open_and_retries`.
///
/// # Errors
/// Only `footer`'s error; the count is left unchanged.
pub(crate) fn advance(
    path: &Path,
    footer: impl FnOnce() -> Result<String, HookError>,
) -> Result<Step, HookError> {
    let (n, warn) = read(path);
    let next = n + 1;
    if next < EVERY {
        return Ok(match write(path, next) {
            Ok(()) => Step::Quiet(warn),
            Err(e) => Step::Quiet(join(warn, e)),
        });
    }
    // Built before the reset: a footer error leaves the count at EVERY - 1.
    let line = footer()?;
    Ok(match write(path, 0) {
        Ok(()) => Step::Deliver(line, warn),
        Err(e) => Step::Quiet(join(warn, e)),
    })
}
