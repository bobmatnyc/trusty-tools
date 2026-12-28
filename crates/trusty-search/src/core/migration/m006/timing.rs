//! Wall-clock splits of the two M006 phases, one log line each (#12402).
//!
//! Why: the planning loop took 349 s of a 649 s pass and nothing said which
//! step was slow. A replay script parses these lines, so the text is fixed.
//! What: [`PlanTimes`] and [`DeleteTimes`] sum elapsed time per step and
//! render the line. The whole line is the log message, not tracing fields, so
//! no subscriber format can change it.
//! Test: `the_planning_split_line_adds_up_to_its_total`,
//! `the_delete_split_line_has_the_parsed_form`.

use std::time::Duration;

/// Time per step of the planning loop; the steps never overlap.
#[derive(Debug, Default)]
pub(super) struct PlanTimes {
    /// Read and text extraction of the candidate files, per batch.
    pub read: Duration,
    /// Content hash of the text read.
    pub hash: Duration,
    /// Read of the recorded file hash.
    pub stored_hash: Duration,
    /// Parse into chunks, a per-file retry included.
    pub parse: Duration,
    /// Split at the embedder window.
    pub split: Duration,
    /// Read of the stored rows of files whose hash proves nothing.
    pub stored_rows: Duration,
}

impl PlanTimes {
    /// The planning line; `other_ms` is what the parts leave of `total`.
    pub(super) fn line(&self, index_id: &str, files: usize, total: Duration) -> String {
        let [read, hash, stored_hash, parse, split, stored_rows] = [
            self.read,
            self.hash,
            self.stored_hash,
            self.parse,
            self.split,
            self.stored_rows,
        ]
        .map(|d| d.as_millis());
        let total = total.as_millis();
        let parts = read + hash + stored_hash + parse + split + stored_rows;
        let other = total.saturating_sub(parts);
        format!(
            "M006: planning time split index_id={index_id} files={files} read_ms={read} \
             hash_ms={hash} stored_hash_ms={stored_hash} parse_ms={parse} split_ms={split} \
             stored_rows_ms={stored_rows} other_ms={other} total_ms={total}"
        )
    }
}

/// Time per step of the delete phase.
#[derive(Debug, Default)]
pub(super) struct DeleteTimes {
    /// The batch loop: re-reads, redb deletes, BM25 and vector drops.
    pub rows: Duration,
    /// The snapshot save.
    pub save: Duration,
    /// The symbol graph rebuild.
    pub symbol_graph: Duration,
}

impl DeleteTimes {
    /// The delete line; `total` also covers the phase's setup.
    pub(super) fn line(&self, index_id: &str, total: Duration) -> String {
        format!(
            "M006: delete time split index_id={index_id} rows_ms={} save_ms={} \
             symbol_graph_ms={} total_ms={}",
            self.rows.as_millis(),
            self.save.as_millis(),
            self.symbol_graph.as_millis(),
            total.as_millis()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sub-millisecond remainders land in `other_ms`, so the parts printed
    /// always add up to the total printed.
    #[test]
    fn the_planning_split_line_adds_up_to_its_total() {
        let us = Duration::from_micros;
        let times = PlanTimes {
            read: us(1_900),
            hash: us(2_900),
            stored_hash: us(3_900),
            parse: us(4_900),
            split: us(5_900),
            stored_rows: us(6_900),
        };
        assert_eq!(
            times.line("idx", 7, us(30_400)),
            "M006: planning time split index_id=idx files=7 read_ms=1 hash_ms=2 \
             stored_hash_ms=3 parse_ms=4 split_ms=5 stored_rows_ms=6 other_ms=9 total_ms=30"
        );
    }

    #[test]
    fn the_delete_split_line_has_the_parsed_form() {
        let ms = Duration::from_millis;
        let times = DeleteTimes {
            rows: ms(1),
            save: ms(2),
            symbol_graph: ms(3),
        };
        assert_eq!(
            times.line("idx", ms(10)),
            "M006: delete time split index_id=idx rows_ms=1 save_ms=2 symbol_graph_ms=3 \
             total_ms=10"
        );
    }
}
