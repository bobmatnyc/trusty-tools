//! Stderr progress for [`super::ingest::Ingest::sweep`] (#12497).
//!
//! Why: a sweep over a cold store reads hundreds of transcripts and sat
//! silent for minutes; stdout carries the Python parity output, so progress
//! goes to stderr only.
//! What: [`Progress::start`] writes the number of files to read; each
//! [`Progress::step`] writes `task_ingest: sweep N/M files, K rows, Xs`
//! every [`EVERY_FILES`] files or [`EVERY`], whichever comes first;
//! [`Progress::finish`] writes the last count when it was not written yet.
//! A sweep with no fresh files writes nothing, so a caller that sweeps every
//! minute does not grow its log.
//! A failed write is ignored: progress never fails a sweep.
//! Test: `cli_sweep_prints_progress_on_stderr_only`, `progress_is_due`,
//! `cli_sweep_with_no_fresh_files_prints_nothing`.
// #12497: progress lines so a sweep never sits silent for minutes.

use std::io::Write;
use std::time::{Duration, Instant};

/// A progress line after this many files at most.
pub const EVERY_FILES: usize = 50;
/// A progress line after this much time at most.
pub const EVERY: Duration = Duration::from_secs(5);

/// The progress of one sweep, written to `out`.
pub struct Progress<'a> {
    out: &'a mut dyn Write,
    total: usize,
    done: usize,
    rows: usize,
    t0: Instant,
    last: Instant,
    last_done: usize,
}

impl<'a> Progress<'a> {
    /// Writes `task_ingest: sweep start, M fresh files` and starts the clock;
    /// writes nothing when `total` is 0.
    pub fn start(out: &'a mut dyn Write, total: usize) -> Self {
        // #12497: no line for an empty sweep (the poller sweeps every 60 s).
        if total > 0 {
            let _ = writeln!(out, "task_ingest: sweep start, {total} fresh files");
        }
        let t0 = Instant::now();
        Self {
            out,
            total,
            done: 0,
            rows: 0,
            t0,
            last: t0,
            last_done: 0,
        }
    }

    /// One file read, adding `rows` messages; writes a line when one is due.
    pub fn step(&mut self, rows: usize) {
        self.done += 1;
        self.rows += rows;
        if due(self.done - self.last_done, self.last.elapsed()) {
            self.line();
        }
    }

    /// Writes the final count unless the last step already wrote it.
    pub fn finish(&mut self) {
        if self.done != self.last_done {
            self.line();
        }
    }

    fn line(&mut self) {
        let _ = writeln!(
            self.out,
            "task_ingest: sweep {}/{} files, {} rows, {:.1}s",
            self.done,
            self.total,
            self.rows,
            self.t0.elapsed().as_secs_f64()
        );
        let _ = self.out.flush();
        self.last = Instant::now();
        self.last_done = self.done;
    }
}

/// Whether a line is due after `files` files and `since` time since the last.
fn due(files: usize, since: Duration) -> bool {
    files >= EVERY_FILES || since >= EVERY
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_due() {
        assert!(!due(EVERY_FILES - 1, EVERY - Duration::from_millis(1)));
        assert!(due(EVERY_FILES, Duration::ZERO));
        assert!(due(1, EVERY));
    }

    #[test]
    fn progress_writes_start_every_fifty_and_the_last_count() {
        let mut buf = Vec::new();
        {
            let mut p = Progress::start(&mut buf, 120);
            for _ in 0..120 {
                p.step(2);
            }
            p.finish();
        }
        let text = String::from_utf8(buf).expect("utf8");
        let heads: Vec<&str> = text
            .lines()
            .map(|l| l.split(" rows").next().unwrap_or(l))
            .collect();
        assert_eq!(
            heads,
            [
                "task_ingest: sweep start, 120 fresh files",
                "task_ingest: sweep 50/120 files, 100",
                "task_ingest: sweep 100/120 files, 200",
                "task_ingest: sweep 120/120 files, 240",
            ]
        );
    }
}
