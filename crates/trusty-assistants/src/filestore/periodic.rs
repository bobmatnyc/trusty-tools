//! The Runner's file store scans: one at start, then one every interval.
//!
//! Why: a change made while ta was down is found by the start scan; one made
//! while it runs shows up within one interval. No file watcher in slice 1.
//! What: [`spawn`] runs, in its own task, one round over every hosted
//! instance at once and then one per `every`. Each scan runs on the blocking
//! pool. An instance without `project_dir` is skipped quietly; any other
//! failure, and every path a scan could not read, goes to the instance's own
//! log when that set of problems changes (an unchanged failure is not
//! repeated every round), and `recovered` when it clears. A round that
//! changed something logs its summary.
//! Test: `super::tests::the_runner_scans_at_start_and_again_each_interval`.

use std::sync::Arc;
use std::time::Duration;

use tokio::task::JoinHandle;

use super::{FileStoreError, Options, ScanReport, scan_home};
use crate::assistants::AssistantHome;
use crate::runner::log::InstanceLog;

/// The shortest interval accepted, so a zero never spins.
const MIN_EVERY: Duration = Duration::from_millis(10);

/// Scan every home now and then every `every`, until the task is aborted.
/// Test: `super::tests::the_runner_scans_at_start_and_again_each_interval`.
pub(crate) fn spawn(
    homes: Vec<(AssistantHome, Arc<InstanceLog>)>,
    every: Duration,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every.max(MIN_EVERY));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The last round's problems per home, so only a change is logged.
        let mut last: Vec<Vec<String>> = vec![Vec::new(); homes.len()];
        loop {
            // The first tick completes at once: the start scan.
            ticker.tick().await;
            for ((home, log), last) in homes.iter().zip(last.iter_mut()) {
                let problems = round(home, log).await;
                if problems != *last {
                    for line in &problems {
                        log.line(line);
                    }
                    if problems.is_empty() {
                        log.line(&format!("file store `{}`: recovered", home.id()));
                    }
                    *last = problems;
                }
            }
        }
    })
}

/// One scan of one home; its summary is logged, its problems returned.
async fn round(home: &AssistantHome, log: &InstanceLog) -> Vec<String> {
    let id = home.id().to_string();
    let target = home.clone();
    let result = tokio::task::spawn_blocking(move || scan_home(&target, &Options::default())).await;
    match result {
        Err(e) => vec![format!("file store `{id}`: the scan task failed ({e})")],
        Ok(Err(FileStoreError::NoProjectDir { .. })) => Vec::new(),
        Ok(Err(e)) => vec![format!("file store `{id}`: not scanned ({e})")],
        Ok(Ok(report)) => report_round(&id, &report, log),
    }
}

/// Log a scan that changed something; return its problems.
fn report_round(id: &str, report: &ScanReport, log: &InstanceLog) -> Vec<String> {
    if report.changes() > 0 || report.baseline {
        log.line(&format!("file store `{id}`: {}", report.summary()));
    }
    report
        .issues
        .iter()
        .map(|issue| {
            format!(
                "file store `{id}`: not read `{}` ({}); its recorded state is kept",
                issue.path.escape_debug(),
                issue.reason
            )
        })
        .collect()
}
