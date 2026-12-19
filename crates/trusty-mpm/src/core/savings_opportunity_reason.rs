//! Why an opportunity row's result was not compressed, and the fold that
//! counts real opportunities per reason (#10973).
//!
//! Why: an opportunity row measured what compression could have saved but not
//! why the `PreToolUse` rewrite left the result alone, so a reader could not
//! tell a piped `git diff | head` from a tool with no filter. And most rows are no
//! opportunity at all: a report counting every row overstates the gap.
//! What: [`SkipReason`] is the `skip_reason` field of an
//! [`OpportunityRow`](crate::core::savings_opportunity::OpportunityRow).
//! [`fold_real_opportunities`] reads a day file's lines and tallies, per
//! reason, only the rows whose `would_compress_bytes < bytes_returned`.
//! Test: `a_legacy_row_without_a_skip_reason_parses_as_unknown`,
//! `the_fold_counts_only_real_opportunities_per_reason`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::core::savings_opportunity::OpportunityRow;

/// Why a tool result reached the model uncompressed, or that it was compressed.
///
/// Why (#10973): each variant is one decision of the `PreToolUse` rewrite
/// guards (`tm hook`), so a report can rank the refusals by bytes left behind.
/// What: serialized `snake_case`. A row written before the field existed, or
/// carrying a value this build does not know, reads as [`SkipReason::Unknown`].
/// #11507: a command with several causes carries the first the gate meets.
/// Test: `a_legacy_row_without_a_skip_reason_parses_as_unknown`,
/// `each_cause_has_a_stable_name_and_old_rows_keep_theirs`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The rewrite applied: the result went through `tm compress`.
    Compressed,
    /// #11560: the rewrite applied, but `tm compress` returned no fewer tokens.
    CompressedNoGain,
    /// A non-Bash result the dry run would not shrink.
    NoGain,
    /// A non-Bash result (subagent, MCP, Read, …): no hook compresses these.
    NonBash,
    /// Rows from before #11507: any chain, pipe, background or redirect, with no
    /// cause named. A current row carries the cause below instead.
    Chained,
    /// A `#` or a trailing `\` the brace-group wrap cannot carry (#7384).
    Unwrappable,
    /// An orchestrator program the rewrite never wraps (`make`, `terraform`, …).
    Orchestrator,
    /// The program word could not be resolved (`sudo -u root …`).
    UnresolvedProgram,
    /// A read verb on a source file (#7120).
    SourceRead,
    /// The derived tool name carries shell metacharacters.
    UnsafeToolName,
    /// No compression filter covers the derived tool name (#6566).
    NoFilter,
    /// The command was empty.
    EmptyCommand,
    /// The hook could not read a cwd, so no rule set could be honoured.
    NoCwd,
    /// A heavy build leased without compression, or refused by the lease.
    HeavyBuild,
    /// Isolation worktree, or a chain step (#11507): the first word is a
    /// `KEY=value` or a wrapper.
    WrapperPrefix,
    /// Isolation worktree: the program is not an executable file.
    NotExecutable,
    /// Isolation worktree: the original matches a `deny` permission rule.
    Denied,
    /// #11507: A line break, quoted or not: the gate reads it as a second command.
    LineBreak,
    /// #11507: A redirect to or from a file (`> f`, `>> f`, `< f`, `&> f`, `2>/dev/null`).
    FileRedirect,
    /// #11507: A redirect of one descriptor to another (`2>&1`, `2>&-`).
    FdRedirect,
    /// #11507: A here-document or here-string (`<<EOF`, `<<<`).
    Heredoc,
    /// #11507: A command or process substitution (`$( )`, backticks, `<( )`).
    Substitution,
    /// #11507: A parenthesis outside a substitution: a subshell, array or function.
    Subshell,
    /// #11507: A brace: a `{ …; }` group, `{a,b}` or `${…}`.
    Brace,
    /// #11507: An `||` list.
    OrChain,
    /// #11507: A `|&` pipe.
    StderrPipe,
    /// #11507: A background `&`.
    Background,
    /// #11507: An operator character that is only text, in quotes or behind a `\`.
    QuotedOperator,
    /// #11507: Quoting the lexer cannot read, such as an unclosed quote.
    Unlexable,
    /// #11507: A `cd` other than one plain leading `cd <dir>`, or a `;` after `cd <dir> &&`.
    CdShape,
    /// #11507: A pipe that is not the last separator: several pipes, or one mid-chain.
    PipePosition,
    /// #11507: A last pipe into anything but a plain stdin reader (`| tee f`).
    PipeTarget,
    /// #11507: An empty step in a chain, such as after a trailing `;`.
    EmptyStep,
    /// #11507: A chain step whose program or verb is not on the allowlist, loops included.
    ProgramNotAllowed,
    /// #11507: A chain step with a listed program and a refused argument (`cargo fmt`).
    ArgumentNotAllowed,
    /// #11507: A chain step the destructive-delete guard refuses.
    DeleteGuard,
    /// #11507: Isolation worktree: a `&&`, `;` or `|` chain, which that shape cannot carry.
    IsolatedChain,
    /// Not decidable: a legacy row, an unknown value, or a Bash call with no command.
    #[default]
    #[serde(other)]
    Unknown,
}

/// Real opportunities for one [`SkipReason`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpportunityTally {
    /// Rows whose dry run would have shrunk the result.
    pub rows: u64,
    /// Sum of those rows' `bytes_returned`.
    pub bytes_returned: u64,
    /// Sum of `bytes_returned - would_compress_bytes` over those rows.
    pub bytes_saveable: u64,
}

/// Fold an opportunity day file's JSONL into per-reason tallies of real opportunities.
///
/// Why (#10973): a row is a real opportunity only when compression would have
/// shrunk it; counting every row reports ~99% of Bash rows as gaps that are not.
/// What: each line that parses as an [`OpportunityRow`] with
/// `would_compress_bytes < bytes_returned` adds to its `skip_reason`'s tally.
/// Lines that do not parse — the `day_full` sentinel, a torn write — are
/// skipped. Every event is counted, so a caller wanting one count per subagent
/// result filters `event` first (see `OpportunityRow`).
/// Test: `the_fold_counts_only_real_opportunities_per_reason`.
pub fn fold_real_opportunities(jsonl: &str) -> BTreeMap<SkipReason, OpportunityTally> {
    let mut tallies: BTreeMap<SkipReason, OpportunityTally> = BTreeMap::new();
    let rows = jsonl
        .lines()
        .filter_map(|line| serde_json::from_str::<OpportunityRow>(line).ok());
    for row in rows.filter(|r| r.would_compress_bytes < r.bytes_returned) {
        let tally = tallies.entry(row.skip_reason).or_default();
        tally.rows += 1;
        tally.bytes_returned += row.bytes_returned;
        tally.bytes_saveable += row.bytes_returned - row.would_compress_bytes;
    }
    tallies
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_legacy_row_without_a_skip_reason_parses_as_unknown() {
        let legacy = r#"{"ts":"2026-11-10T00:00:00Z","session_id":"s1","event":"PostToolUse","tool_type":"bash","tool_name":"cd /x","bytes_returned":900,"bytes_scanned":900,"would_compress_bytes":900}"#;
        let row: OpportunityRow = serde_json::from_str(legacy).expect("a legacy row parses");
        assert_eq!(row.skip_reason, SkipReason::Unknown);
        assert_eq!(row.bytes_returned, 900);
        let future = legacy.replace('}', r#","skip_reason":"from_a_newer_build"}"#);
        let row: OpportunityRow = serde_json::from_str(&future).expect("parses");
        assert_eq!(row.skip_reason, SkipReason::Unknown);
    }

    /// #11507: the names are ledger data, so a rename would split a cause.
    #[test]
    fn each_cause_has_a_stable_name_and_old_rows_keep_theirs() {
        for (reason, name) in [
            (SkipReason::Chained, "chained"),
            (SkipReason::WrapperPrefix, "wrapper_prefix"),
            (SkipReason::LineBreak, "line_break"),
            (SkipReason::FileRedirect, "file_redirect"),
            (SkipReason::FdRedirect, "fd_redirect"),
            (SkipReason::Heredoc, "heredoc"),
            (SkipReason::Substitution, "substitution"),
            (SkipReason::Subshell, "subshell"),
            (SkipReason::Brace, "brace"),
            (SkipReason::OrChain, "or_chain"),
            (SkipReason::StderrPipe, "stderr_pipe"),
            (SkipReason::Background, "background"),
            (SkipReason::QuotedOperator, "quoted_operator"),
            (SkipReason::Unlexable, "unlexable"),
            (SkipReason::CdShape, "cd_shape"),
            (SkipReason::PipePosition, "pipe_position"),
            (SkipReason::PipeTarget, "pipe_target"),
            (SkipReason::EmptyStep, "empty_step"),
            (SkipReason::ProgramNotAllowed, "program_not_allowed"),
            (SkipReason::ArgumentNotAllowed, "argument_not_allowed"),
            (SkipReason::DeleteGuard, "delete_guard"),
            (SkipReason::IsolatedChain, "isolated_chain"),
        ] {
            assert_eq!(serde_json::to_value(reason).expect("serializes"), name);
            let read: SkipReason = serde_json::from_value(name.into()).expect("parses");
            assert_eq!(read, reason);
        }
    }

    #[test]
    fn the_fold_counts_only_real_opportunities_per_reason() {
        let line = |reason: &str, returned: u64, would: u64| {
            format!(
                r#"{{"ts":"t","session_id":"s","event":"PostToolUse","tool_type":"bash","tool_name":"x","bytes_returned":{returned},"bytes_scanned":{returned},"would_compress_bytes":{would},"skip_reason":"{reason}"}}"#
            )
        };
        let jsonl = [
            line("chained", 1_000, 400),
            line("chained", 500, 100),
            line("chained", 800, 800), // no gain: not an opportunity
            line("no_filter", 300, 300),
            line("non_bash", 2_000, 2_500), // grew: not an opportunity
            line("source_read", 900, 300),
            r#"{"ts":"t","event":"day_full","day_cap_bytes":8}"#.to_string(),
            "{torn".to_string(),
        ]
        .join("\n");
        let tallies = fold_real_opportunities(&jsonl);
        assert_eq!(
            tallies.get(&SkipReason::Chained),
            Some(&OpportunityTally {
                rows: 2,
                bytes_returned: 1_500,
                bytes_saveable: 1_000,
            })
        );
        assert_eq!(tallies[&SkipReason::SourceRead].rows, 1);
        assert_eq!(tallies.len(), 2, "{tallies:?}");
    }
}
