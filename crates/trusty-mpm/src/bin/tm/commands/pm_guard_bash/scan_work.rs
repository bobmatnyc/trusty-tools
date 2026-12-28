//! Inner-loop work counters for the here-document scanners (#9720) and the
//! credential-print slice readers (#9715).
//!
//! Why: a scan whose work grows with the square of its `<<` count turns a
//! 64 KiB command into a hook timeout, and a timed-out hook lets the command
//! through. A wall-clock test of that depends on the host; a count of the
//! inner-loop steps does not.
//! What: [`charge`] adds `units` to one [`Site`]'s counter. Outside tests it
//! does nothing. Under `cfg(test)` the counters are thread-local, so tests
//! running in parallel do not share them, and the test-only `take` reads and
//! resets one.
//! Test: `heredoc_operators_track_pending_lows_in_linear_work_9720`,
//! `heredoc_bodies_look_up_operators_in_log_work_9720`,
//! `heredoc_operators_find_each_line_end_once_9720`,
//! `heredoc_bodies_answer_span_queries_in_log_work_9720`,
//! `heredoc_bodies_check_arithmetic_shifts_in_linear_work_9720`,
//! `credential_print_tests::wide_bracket_runs_scan_in_linear_work`,
//! `credential_print_tests::arithmetic_reading_stays_linear_8771`,
//! `write_targets_judge_each_heredoc_substitution_once_12431`,
//! `a_word_builds_no_more_readings_than_the_limit_13033`,
//! `a_nested_command_is_read_once_per_level_13972`.

/// The scan loops #9720 found quadratic, and the credential-print readers
/// handed a slice of a stage (#8771, #9715).
#[derive(Clone, Copy)]
pub(crate) enum Site {
    /// The walk's low-water marks of the operators waiting for a body.
    PendingLow,
    /// Finding a line's `<<` in the walk's operator list.
    OperatorLookup,
    /// Bytes searched for the end of an operator's line.
    LineEnd,
    /// Span-list probes behind a `HeredocBodies` query.
    SpanProbe,
    /// Lines compared while asking whether an arithmetic `<<` could end.
    AmbiguousEnd,
    /// #8771: bytes of a stage handed to a credential-print arithmetic reader.
    ArithRead,
    /// #9715: bytes a credential-print taint reader walks (`reads_tainted`,
    /// each `expands_at` level), so a per-opener rescan shows as a count.
    TaintRead,
    /// #12431: texts the write-target walk judges (`targets_at` entries), so
    /// a body judged once per route per level shows as a count.
    JudgedBody,
    /// #13033: values and readings the assigned-destination reader builds.
    Reading,
    /// #13972: bytes of each text the assignment and unseen-code readers read,
    /// so a text read again at every wrapper level shows as a count.
    TextRead,
}

/// Count `units` of work at `site`; a no-op outside tests.
#[cfg(not(test))]
#[inline(always)]
pub(crate) fn charge(_site: Site, _units: usize) {}

/// Count `units` of work at `site` on this thread.
#[cfg(test)]
pub(crate) fn charge(site: Site, units: usize) {
    crate::commands::pm_guard_text_clock::tests::step();
    counters::UNITS.with(|all| {
        let cell = &all[site as usize];
        cell.set(cell.get().saturating_add(units as u64));
    });
}

/// This thread's count at `site` since the last call, which resets it.
#[cfg(test)]
pub(crate) fn take(site: Site) -> u64 {
    counters::UNITS.with(|all| all[site as usize].replace(0))
}

#[cfg(test)]
mod counters {
    use std::cell::Cell;

    thread_local! {
        /// One counter per [`super::Site`].
        pub(super) static UNITS: [Cell<u64>; 10] = const { [const { Cell::new(0) }; 10] };
    }
}
