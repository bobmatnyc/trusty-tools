//! Start trusty-analyze on demand and carry its stderr tail on failure (#12486).
//!
//! Why: the probe starts trusty-analyze `quiet`, so the child's stderr goes to
//! `trusty-analyze.stderr.log` beside its socket (#8103). A child that exited
//! before binding then reached `tctl status` and `verify` as a bare exit
//! status, with the child's own reason left in a log nobody was pointed at.
//! What: [`start_on_demand_analyze`] records the log length before the spawn
//! and, when the start fails, appends the lines the child wrote after that
//! point to the error. The failure stays a failure; only its text grows.
//! Test: `on_demand_start_tests.rs`, and
//! `probe_http::tests::analyze_spawn_failure_carries_the_child_stderr_tail`.

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// Most child stderr lines a failure message carries.
const TAIL_LINES: usize = 12;

/// Most bytes read back from the log, so a chatty child cannot flood the probe.
const TAIL_BYTES: u64 = 16 * 1024;

/// Start trusty-analyze on `socket`, or explain why it did not start.
///
/// Why: see the module docs — the operator needs the child's own reason.
/// What: `Ok(())` when something serves `socket` afterwards. `Err` carries the
/// supervisor's error, then the child's stderr written during this attempt, or
/// a line saying the log was empty or unreadable.
/// Test: `analyze_spawn_failure_carries_the_child_stderr_tail`.
pub async fn start_on_demand_analyze(socket: &Path) -> Result<(), String> {
    let handle = trusty_common::uds::OnDemandAnalyze::at(socket).quiet();
    let log = handle.stderr_log().map(Path::to_path_buf);
    // #12486: the log is shared by every start; only this attempt's bytes count.
    let offset = log.as_deref().map_or(0, log_len);
    match handle.ensure_running().await {
        Ok(_) => Ok(()),
        Err(e) => Err(match log.as_deref() {
            Some(path) => format!("{e}{}", describe_tail(path, offset)),
            None => e.to_string(),
        }),
    }
}

/// Current length of `path`, or 0 when it does not exist or cannot be read.
fn log_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// The suffix naming what the child wrote to `path` after `offset`.
///
/// What: ` — child stderr (<path>): a | b`, or a suffix saying the child wrote
/// nothing or the log could not be read. Never empty, so the operator always
/// learns where to look.
/// Test: `describe_tail_*` in `on_demand_start_tests.rs`.
pub(crate) fn describe_tail(path: &Path, offset: u64) -> String {
    match read_tail_since(path, offset) {
        Ok(lines) if lines.is_empty() => {
            format!(" — the child wrote no stderr to {}", path.display())
        }
        Ok(lines) => format!(
            " — child stderr ({}): {}",
            path.display(),
            lines.join(" | ")
        ),
        Err(e) => format!(
            " — could not read the child's stderr log {}: {e}",
            path.display()
        ),
    }
}

/// The last [`TAIL_LINES`] non-blank lines written to `path` after `offset`.
///
/// What: a file shorter than `offset` was rotated at open (#8103), so it is
/// read from its start. At most [`TAIL_BYTES`] are read; a missing file is no
/// lines.
pub(crate) fn read_tail_since(path: &Path, offset: u64) -> std::io::Result<Vec<String>> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let start = if len < offset { 0 } else { offset };
    let start = start.max(len.saturating_sub(TAIL_BYTES));
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<String> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .map(str::to_owned)
        .collect();
    let skip = lines.len().saturating_sub(TAIL_LINES);
    Ok(lines.into_iter().skip(skip).collect())
}

#[cfg(test)]
#[path = "on_demand_start_tests.rs"]
mod tests;
