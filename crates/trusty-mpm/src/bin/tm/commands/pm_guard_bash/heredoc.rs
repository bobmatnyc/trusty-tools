//! Here-document body detection for the PM Bash guard (issue #5356).
//!
//! Why: [`super::has_file_write_redirection`] treats any unquoted `>` as a
//! file-write redirection, and [`super::shell_lex::QuoteScan`] only knows `'`
//! and `"`. A here-document body is quoted data to the shell but plain text to
//! that scan, so a `>` that is script content — a Python `len(k) > 3`
//! comparison, an `->` arrow in prose — read as a redirect. The read-only
//! command was then classified [`super::SHELL_EDIT_REASON`], which is
//! budget-eligible: three such reads were ALLOWED silently while consuming the
//! PM's per-turn file-change budget, and the fourth was denied as "PM
//! file-change budget 3/3 used this turn" with zero files changed.
//! What: [`HeredocBodies::scan`] returns the byte ranges of a command's
//! here-document bodies, so a scanner can skip a metacharacter that is body
//! content. Only the BODY is claimed — the operator line keeps its live
//! syntax, so `python3 <<'PY' > out.rs` still reads as a redirect. The scan
//! claims nothing at all (preserving the pre-#5356 over-deny) whenever it
//! cannot parse with confidence: unbalanced quotes outside every body (#8111
//! lets an apostrophe INSIDE a body through), or a `<<` whose delimiter
//! never appears on a line of its own, which is also what an arithmetic
//! `$((1 << 3))` looks like.
//! Test: `heredoc_bodies_*` in this module's `tests` submodule;
//! `has_file_write_redirection_ignores_heredoc_body` and
//! `evaluate_bash_command_allows_readonly_heredoc_script` in the parent's.

use super::credential_print::{OperatorCtx, heredoc_operators};
use super::heredoc_line::{comment_imbalance_is_data, line_runs_a_shell};
use super::shell_lex::{Nest, QuoteScan};

#[path = "heredoc_delimiter.rs"]
mod heredoc_delimiter;
// #9720: the inner-loop work counters the linear-time tests read.
#[path = "scan_work.rs"]
pub(super) mod scan_work;

pub(super) use heredoc_delimiter::delimiter_word;
use heredoc_delimiter::{Delimiter, delimiters_on};
use scan_work::{Site, charge};
use std::collections::HashMap;
use std::mem::take;

/// One here-document body and the line that opened it (#8756).
///
/// What: `span` is the body's half-open byte range, `operator_line` the range
/// of the line that opened it, and `expands` is `true` when the delimiter was
/// unquoted, so the shell runs every `$( … )` and backtick in the body.
/// [`HeredocBodies::data`] lists the bodies handed to something other than a
/// shell; #9180: [`HeredocBodies::bodies`] lists every body.
#[derive(Clone)]
pub(crate) struct DataBody {
    pub(crate) span: (usize, usize),
    pub(crate) operator_line: (usize, usize),
    pub(crate) expands: bool,
}

/// The operators of `ops` (in byte order) inside `[start, end)` (#12429).
fn ops_in(ops: &[(usize, OperatorCtx)], (start, end): (usize, usize)) -> &[(usize, OperatorCtx)] {
    let from = ops.partition_point(|&(at, _)| at < start);
    let to = from + ops[from..].partition_point(|&(at, _)| at < end);
    &ops[from..to]
}

/// Byte ranges of a command's here-document bodies.
///
/// Why: the guard's byte scanners need one shared answer to "is this byte
/// here-document content rather than shell syntax", computed once per command.
/// What: `spans` holds half-open `[start, end)` ranges covering the text
/// between a here-document's operator line and its terminator line, terminator
/// excluded. `frames` holds the wider separator-suppression ranges #6946 needs
/// — see [`HeredocBodies::suppresses_separator`]. `data` holds the subset
/// of `spans` whose operator line hands the body to something other than a
/// shell, which is the subset [`split_heredoc_bodies`] may lift out of the
/// command text (#7266). All three are empty whenever [`HeredocBodies::scan`]
/// could not parse the command with confidence.
/// Test: `heredoc_bodies_*`.
pub(super) struct HeredocBodies {
    spans: Vec<(usize, usize)>,
    pub(super) frames: Vec<(usize, usize)>,
    data: Vec<DataBody>,
    /// #9155: every body whose delimiter was unquoted, data or shell source.
    expanding: Vec<(usize, usize)>,
    /// #9180: every body found, an unterminated one to the end of input, kept
    /// even when the scan claims nothing, so what a shell runs is still read.
    bodies: Vec<DataBody>,
    /// #9150: a delimiter word this scan cannot split as the shell does.
    unscannable: bool,
    /// #9180: a code `<<` was read but the scan claimed nothing for it.
    lost: bool,
}

/// What an abandoned [`HeredocBodies::collect`] still found (#9155, #9180).
struct Partial {
    expanding: Vec<(usize, usize)>,
    bodies: Vec<DataBody>,
}

/// Why [`HeredocBodies::collect`] gave up on a command.
enum Abandon {
    /// An operator line's own quotes do not close: claim nothing and leave
    /// every byte live. #9180: the bodies found up to there are kept.
    NoConfidence(Partial),
    /// #9150: a delimiter word the shell reads differently from this scan.
    /// #9180: also a line continuation that moves where a body starts or
    /// ends in a way this scan cannot place.
    Delimiter,
    /// #9155: a code `<<` with no terminator line. The shell runs that body
    /// to the end of input, so every byte stays live as under
    /// [`Abandon::NoConfidence`], but the unquoted-delimiter bodies found up
    /// to there — this one included, to the end of input — still expand.
    /// #9180: every body found up to there, this one included, is kept too.
    Unterminated(Partial),
}

/// Deny reason for a here-document delimiter the guard cannot read (#9150).
pub(crate) const HEREDOC_DELIMITER_REASON: &str = "this command opens a here-document the \
     guard cannot delimit: its delimiter word is not letters, digits, `_`, `.` and `-` (bare, \
     in one pair of quotes, or `\\`-escaped), or its `<<` sits in arithmetic or in a `$(…)` or \
     backtick that closes on the same line while a later line matches the word, or a `\\`-newline \
     line continuation joins two `<`, follows a `#` on a here-document operator line, or joins an \
     unquoted body's line to the line that would end it (#9180). The shell may end that body at a different line than the \
     guard finds, so the guard cannot tell which lines run (#9150). Use a plain delimiter such as \
     `<<'EOF'` in plain command position, with no `\\` at the end of the operator line or of the \
     body line before the terminator.";

impl HeredocBodies {
    /// Locate every here-document body in `command`.
    ///
    /// What: walks the command line by line. Each line contributes the
    /// delimiters of the here-document operators it opens ([`delimiters_on`]),
    /// and the lines after it are consumed as those bodies in order, each
    /// running to its own terminator line. A delimiter with no terminator line
    /// abandons the whole scan and yields no spans, so an unterminated
    /// here-document and an arithmetic left-shift both leave every byte live;
    /// #9155: an unterminated code `<<` still records the unquoted bodies, its
    /// own to the end of input, in [`HeredocBodies::expanding`].
    ///
    /// #6946: each body also contributes a `frames` entry, unless its operator
    /// line names a shell ([`line_runs_a_shell`]) — see
    /// [`HeredocBodies::suppresses_separator`].
    ///
    /// #9180: the classifier entry point for here-document structure.
    /// Why: a body the guard misplaces is a command it misreads — a shell's
    /// body read as data hides what it nests, and a continuation that moves a
    /// body's first or last line turns data into commands or commands into
    /// data. What: an operator line runs on across each `\`-newline
    /// continuation, as the shell reads it, so its body starts after the last
    /// joined line; a continuation the scan cannot place refuses the command
    /// ([`HeredocBodies::is_unscannable`]). Every body found is kept in
    /// [`HeredocBodies::bodies`] even when the scan claims nothing — an
    /// unterminated body, or a command whose quotes do not balance — and
    /// [`HeredocBodies::lost_confidence`] reports that the scan gave up on a
    /// code `<<`, so a rule can fail closed.
    /// Test: `heredoc_bodies_cover_a_quoted_delimiter_body`,
    /// `heredoc_bodies_claim_nothing_when_unterminated`,
    /// `heredoc_bodies_span_two_heredocs_on_one_line`,
    /// `heredoc_frames_cover_the_terminator_line`,
    /// `heredoc_frames_are_empty_for_a_shell_operator_line`,
    /// `heredoc_bodies_follow_a_continued_operator_line_9180`,
    /// `heredoc_bodies_refuse_a_continuation_they_cannot_place_9180`,
    /// `heredoc_bodies_keep_every_body_when_abandoned_9180`,
    /// `heredoc_scan_finds_nothing_without_an_angle_bracket_9699`,
    /// `heredoc_bodies_claim_a_body_between_two_apostrophes_13057`.
    pub(super) fn scan(command: &str) -> Self {
        // #9699: with no `<` there is no operator and no `<`-joining
        // continuation, so the full scan finds nothing; skip its cost.
        if !command.contains('<') {
            return Self::empty();
        }
        // #9150: only a `<<` the shell reads as an operator opens a body.
        let ops = heredoc_operators(command);
        let mut found = Self::scan_with(command, &ops);
        // #9180: only a code `<<` can be lost; a stray quote alone is not.
        found.lost &= ops.iter().any(|(_, ctx)| *ctx == OperatorCtx::Code);
        found
    }

    /// [`HeredocBodies::scan`] against the command's operators `ops`.
    fn scan_with(command: &str, ops: &[(usize, OperatorCtx)]) -> Self {
        // #9720: `delimiters_on` binary-searches `ops`, which the walk pushes
        // in byte order.
        debug_assert!(ops.windows(2).all(|w| w[0].0 < w[1].0), "ops out of order");
        // #13057: a rest that balances under either map once the bodies found
        // are blanked shows the bodies were read where the shell reads them.
        let balances = |spans: &[(usize, usize)]| {
            let blanked = blank_spans(command, spans);
            QuoteScan::new(&blanked).balanced || QuoteScan::nested(&blanked).balanced
        };
        // #13057: the nesting map reads a `<<` in `"$( … )"` as code (C1). It
        // still reads body prose as live quotes, so two bodies' apostrophes
        // can quote the operator line between them; a rest that no longer
        // balances sends the scan to each operator line's own quotes (C2).
        let nested = QuoteScan::nested(command);
        if nested.balanced {
            let whole = Self::collect(command, Some(&nested), ops);
            if !matches!(&whole, Ok(found) if !balances(&found.spans)) {
                return Self::settle(whole);
            }
        }
        // #8111: an apostrophe in a BODY (`it's`) unbalances the whole-command
        // map, and claiming nothing made that body prose live shell. Retry with
        // each operator line's own quotes; keep the answer only when blanking
        // the bodies it found leaves the rest of the command balanced.
        let flat = QuoteScan::new(command);
        match Self::collect(command, None, ops) {
            Ok(found)
                if !found.spans.is_empty()
                    && (balances(&found.spans)
                        // #10687: a comment apostrophe (`./x.sh # don't`) is no
                        // live quote; kept only for data readers and
                        // comment-safe text.
                        || comment_imbalance_is_data(
                            command,
                            &blank_spans(command, &found.spans),
                            &found.bodies,
                        )) =>
            {
                found
            }
            // #13057: the flat whole-command reading, as before, when the
            // line-by-line one is not consistent.
            _ if flat.balanced => Self::settle(Self::collect(command, Some(&flat), ops)),
            // #9180: claim nothing, but keep what a shell runs and expands.
            Ok(found) => Self {
                expanding: found.expanding,
                bodies: found.bodies,
                lost: !found.spans.is_empty(),
                ..Self::empty()
            },
            Err(why) => Self::settle(Err(why)),
        }
    }

    /// Whether the scan read a code `<<` but claimed no body for it (#9180):
    /// an unterminated body, an operator line whose quotes do not close, or a
    /// command whose quotes do not balance around its bodies. Every byte then
    /// stays live, but the guard cannot say which lines are data.
    ///
    /// Test: `heredoc_bodies_keep_every_body_when_abandoned_9180`.
    pub(super) fn lost_confidence(&self) -> bool {
        self.lost
    }

    /// Every body found, with its operator line, in order — kept when the
    /// scan claims nothing (#9180).
    pub(super) fn bodies(&self) -> &[DataBody] {
        &self.bodies
    }

    /// Whether `command` opens a here-document whose delimiter this scan
    /// cannot read as the shell does (#9150).
    ///
    /// Why: such a scan claims no bodies, and every rule then reads every byte
    /// as live — but the guard still cannot say where the shell's body ends, so
    /// [`super::unclassifiable_command`] refuses the command outright.
    /// Test: `heredoc_bodies_refuse_a_delimiter_split_by_a_word_break`.
    pub(super) fn is_unscannable(&self) -> bool {
        self.unscannable
    }

    /// A [`HeredocBodies::collect`] result as a scan: an abandoned scan claims
    /// nothing, and #9150 records a delimiter it could not read.
    fn settle(collected: Result<Self, Abandon>) -> Self {
        match collected {
            Ok(found) => found,
            // #9155: claim nothing, but keep what the shell still expands;
            // #9180: and every body, so a shell-run one is still read whole.
            Err(Abandon::Unterminated(partial) | Abandon::NoConfidence(partial)) => Self {
                expanding: partial.expanding,
                bodies: partial.bodies,
                lost: true,
                ..Self::empty()
            },
            Err(Abandon::Delimiter) => Self {
                unscannable: true,
                ..Self::empty()
            },
        }
    }

    /// The line walk behind [`HeredocBodies::scan`]: `quotes` is the
    /// whole-command map, or `None` to read each operator line's quotes alone.
    /// [`Abandon::Unterminated`] back when a delimiter has no terminator line
    /// (#9155), [`Abandon::NoConfidence`] when an operator line's own quotes
    /// do not close; [`Abandon::Delimiter`]
    /// when [`delimiters_on`] cannot read a delimiter word, or an ambiguous
    /// `<<` would claim a body (#9150), or a continuation joins two `<`,
    /// follows a `#` on an operator line, or moves an unquoted body's end
    /// ([`body_span`], #9180).
    fn collect(
        command: &str,
        quotes: Option<&QuoteScan>,
        ops: &[(usize, OperatorCtx)],
    ) -> Result<Self, Abandon> {
        let lines = line_spans(command);
        let mut spans = Vec::new();
        let mut frames = Vec::new();
        let mut data = Vec::new();
        let mut expanding = Vec::new();
        let mut bodies = Vec::new();
        let mut later: Option<LineIndex> = None;
        let mut bodiless = false;
        // #13057: an operator line ended inside `"$(`, whose body counts only
        // if that substitution closes by the end of the command.
        let mut deferred = false;
        // #12429: the quote state a multi-line `"…"` carries into a line;
        // #13057: and the `$( … )`/backtick contexts open around it.
        let mut carried = Nest::default();
        let mut line = 0;
        while line < lines.len() {
            let (start, mut end) = lines[line];
            // #9180: the shell reads an operator line on across each
            // continuation, so its body starts after the last joined line.
            let mut joined = false;
            while line + 1 < lines.len() && continues(command, lines[line], quotes) {
                if fuses_a_redirect(command, lines[line].1) {
                    return Err(Abandon::Delimiter);
                }
                line += 1;
                end = lines[line].1;
                joined = true;
            }
            let operator_line = &command[start..end];
            let delimiters = match quotes {
                Some(quotes) => delimiters_on(operator_line, (start, start), quotes, ops),
                None => {
                    let (own, nest) = QuoteScan::nested_from(operator_line, take(&mut carried));
                    // #9150: an unclosed quote in a delimiter word is a
                    // delimiter the shell reads past this line.
                    let read = delimiters_on(operator_line, (start, 0), &own, ops);
                    // #8878: only a line that opens a body; a line starting a
                    // multi-line `"…"` opens none, and abandoning there left a
                    // quoted body's `(` live (Architect `cat >> … <<'EOF'`).
                    // #8878 critic: it passes only when every operator so far
                    // opened a body and none sits on this line.
                    // #12429: later lines are read in the quote state this
                    // line carries, so a multi-line `"…"` before a later `<<`
                    // no longer abandons the scan. A code `<<` that state
                    // marks quoted opens no body, so the line is bodiless and
                    // the next unbalanced line abandons.
                    let here = ops_in(ops, (start, end));
                    let opens = read
                        .as_ref()
                        .is_some_and(|d| bodiless || !here.is_empty() || !d.is_empty());
                    // #13057: a line may end inside an open `$(` (`--body "$(cat
                    // <<'EOF'`); only an open quote abandons.
                    if nest.quoted() && opens {
                        return Err(Abandon::NoConfidence(Partial { expanding, bodies }));
                    }
                    deferred |= opens && nest.inside_quotes();
                    carried = nest;
                    read
                }
            };
            let delimiters = delimiters.ok_or(Abandon::Delimiter)?;
            // #8878 critic: an operator line that opened no body, or a `<<`
            // whose body the guard cannot place.
            bodiless |= delimiters.iter().any(|d| d.ambiguous)
                || delimiters.is_empty() && ops.iter().any(|(at, _)| (start..end).contains(at));
            // #9180: a `#` can end the line's code before the continuation the
            // walk followed, and then the body starts a line earlier.
            if joined && !delimiters.is_empty() && has_comment_mark(command, (start, end), quotes) {
                return Err(Abandon::Delimiter);
            }
            let framing = !delimiters.is_empty() && !line_runs_a_shell(operator_line);
            line += 1;
            for delimiter in delimiters {
                if delimiter.ambiguous {
                    // #9150: a shell that reads this `<<` as an operator
                    // ends its body at a line the guard cannot place.
                    // #9720: one index of the lines answers every such `<<`.
                    let index = later.get_or_insert_with(|| LineIndex::new(command, &lines));
                    if index.ends_from(line, &delimiter) {
                        return Err(Abandon::Delimiter);
                    }
                    continue;
                }
                let Some(body) = body_span(command, &lines, line, &delimiter)? else {
                    // #9155: bash runs an unterminated body to end of input, so
                    // an unquoted one expands there; `X ` never ends `<<X`.
                    let rest = lines.get(line).map_or(command.len(), |l| l.0);
                    if rest < command.len() {
                        if !delimiter.quoted {
                            expanding.push((rest, command.len()));
                        }
                        // #9180: a shell's unterminated body is still read whole.
                        bodies.push(DataBody {
                            span: (rest, command.len()),
                            operator_line: (start, end),
                            expands: !delimiter.quoted,
                        });
                    }
                    return Err(Abandon::Unterminated(Partial { expanding, bodies }));
                };
                if body.span.0 < body.span.1 {
                    bodies.push(DataBody {
                        span: body.span,
                        operator_line: (start, end),
                        expands: !delimiter.quoted,
                    });
                    spans.push(body.span);
                    if !delimiter.quoted {
                        // #9155: the shell expands this body whoever runs it.
                        expanding.push(body.span);
                    }
                    if framing {
                        // #7266: a body its operator line does not hand to a
                        // shell is data, so no word in it is a path the
                        // command opens.
                        data.push(DataBody {
                            span: body.span,
                            operator_line: (start, end),
                            expands: !delimiter.quoted,
                        });
                    }
                }
                if framing {
                    // The frame opens on the newline that ended the operator
                    // line so that separator too stops splitting.
                    frames.push((body.span.0.saturating_sub(1), body.frame_end));
                }
                line = body.next_line;
            }
        }
        if deferred && carried != Nest::default() {
            return Err(Abandon::NoConfidence(Partial { expanding, bodies }));
        }
        // #9720: the span queries binary-search these, so each must be in
        // order and disjoint, as the forward line walk pushes them.
        let ordered = |r: &[(usize, usize)]| r.windows(2).all(|w| w[0].1 <= w[1].0);
        debug_assert!(ordered(&spans) && ordered(&frames), "spans out of order");
        Ok(Self {
            spans,
            frames,
            data,
            expanding,
            bodies,
            unscannable: false,
            lost: false,
        })
    }

    /// The no-confidence result: every byte stays live shell syntax.
    fn empty() -> Self {
        Self {
            spans: Vec::new(),
            frames: Vec::new(),
            data: Vec::new(),
            expanding: Vec::new(),
            bodies: Vec::new(),
            unscannable: false,
            lost: false,
        }
    }

    /// The end of the body that starts at `idx`, when its operator line hands
    /// it to a shell (`bash <<'EOF'`), so the body is shell source (#8730).
    ///
    /// #9720: `spans` and `data` are in order with distinct starts, so both
    /// lookups are binary searches.
    /// Test: `write_targets_read_a_shell_heredoc_body`,
    /// `heredoc_bodies_answer_span_queries_in_log_work_9720`.
    pub(super) fn shell_body_starting_at(&self, idx: usize) -> Option<usize> {
        let span = self.spans.get(self.spans.partition_point(|s| {
            charge(Site::SpanProbe, 1);
            s.0 < idx
        }))?;
        let data = self.data.get(self.data.partition_point(|d| {
            charge(Site::SpanProbe, 1);
            d.span.0 < idx
        }));
        (span.0 == idx && data.is_none_or(|d| d.span != *span)).then_some(span.1)
    }

    /// Every claimed body's half-open span, in order (#9155); #9180: the
    /// shell-run reader moved to [`Self::bodies`], so only tests ask.
    #[cfg(test)]
    pub(super) fn spans(&self) -> &[(usize, usize)] {
        &self.spans
    }

    /// The data bodies: those whose operator line hands them to something
    /// other than a shell (#8756).
    pub(super) fn data(&self) -> &[DataBody] {
        &self.data
    }

    /// Every body whose delimiter was unquoted, in order (#9155).
    ///
    /// Why: the shell expands `$( … )` and backticks in such a body before any
    /// program reads it, so a `'` there is a literal character, not quoting.
    /// [`Self::data`] omits a body a shell runs (`bash <<X`), which hid a
    /// single-quoted `$(rm -rf /)` from the delete floor.
    /// What: the span of every unquoted-delimiter body, data or shell source;
    /// an unterminated one runs to the end of input, though no span is claimed.
    /// Test: `heredoc_bodies_record_every_expanding_body_9155`,
    /// `heredoc_bodies_expand_an_unterminated_unquoted_body_9155`.
    pub(super) fn expanding(&self) -> &[(usize, usize)] {
        &self.expanding
    }

    /// The end of the shell-source body (see [`Self::shell_body_starting_at`])
    /// holding byte `idx`, if any (#9146). #9720: binary searches, as there.
    /// Test: `grouped_steps_emits_operators_and_scopes_a_shell_heredoc_9146`.
    pub(super) fn shell_body_containing(&self, idx: usize) -> Option<usize> {
        let at = self.spans.partition_point(|s| {
            charge(Site::SpanProbe, 1);
            s.0 <= idx
        });
        let span = self.spans.get(at.checked_sub(1)?)?;
        if idx >= span.1 {
            return None;
        }
        let data = self.data.get(self.data.partition_point(|d| {
            charge(Site::SpanProbe, 1);
            d.span.0 < span.0
        }));
        data.is_none_or(|d| d.span != *span).then_some(span.1)
    }

    /// Whether byte `idx` is here-document body content.
    ///
    /// Test: `heredoc_bodies_exclude_the_operator_line`,
    /// `heredoc_bodies_answer_span_queries_in_log_work_9720`.
    pub(super) fn contains(&self, idx: usize) -> bool {
        // #9720: callers ask per byte; a binary search, not a scan.
        covers(&self.spans, idx)
    }

    /// Whether byte `idx` is here-document framing, so a separator there is
    /// data rather than a composition operator (#6946).
    ///
    /// Why: [`super::split_shell_segments_raw`] cuts on every bare newline, so
    /// `cat <<'EOF' > notes.md` / `git commit -m wip` / `EOF` reached the
    /// ADR-0049 composed-commit guard as three segments and the whole call was
    /// denied — with no git process anywhere in it. The body is stdin data to
    /// `cat`; nothing in it runs.
    /// What: `true` across a body, the newline that opened it, and its
    /// terminator line — the terminator is delimiter text, not a segment of its
    /// own. `false` for every byte of the operator line, which keeps its live
    /// syntax, and for every body whose operator line names a shell, where the
    /// body IS shell source and its separators must still split.
    /// Test: `heredoc_frames_cover_the_terminator_line`,
    /// `heredoc_frames_are_empty_for_a_shell_operator_line`,
    /// `split_shell_segments_keeps_a_heredoc_body_whole`.
    pub(super) fn suppresses_separator(&self, idx: usize) -> bool {
        // #9720: callers ask per byte; a binary search, not a scan.
        covers(&self.frames, idx)
    }

    /// `command` with each `'`, `"` and backtick inside a data-body frame made
    /// a space (#12429).
    ///
    /// Why: an apostrophe in a `cat <<'E'` body is data, but a whole-command
    /// [`QuoteScan`] read it as an open quote, so a `(` or `;` in a
    /// double-quoted string elsewhere read as live syntax and a commit there
    /// could not be placed (GP-019).
    /// What: only quote bytes in the frames [`Self::suppresses_separator`]
    /// answers for change, so every offset, every body and its terminator
    /// survive a rescan; a body a shell runs keeps its own quotes.
    /// Test: `grouped_steps_reads_a_heredoc_apostrophe_as_data_12429`,
    /// `the_logged_architect_command_passes_the_commit_rule_12429`.
    pub(super) fn blank_frame_quotes(&self, command: &str) -> String {
        let mut bytes = command.as_bytes().to_vec();
        for &(start, end) in &self.frames {
            for byte in &mut bytes[start..end] {
                if matches!(*byte, b'\'' | b'"' | b'`') {
                    *byte = b' ';
                }
            }
        }
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

/// Whether one of `ranges`, half-open, in order and disjoint, holds `idx`
/// (#9720): only the first range ending past `idx` can.
///
/// Test: `heredoc_bodies_answer_span_queries_in_log_work_9720`.
fn covers(ranges: &[(usize, usize)], idx: usize) -> bool {
    let first = ranges.partition_point(|(_, end)| {
        charge(Site::SpanProbe, 1);
        *end <= idx
    });
    ranges.get(first).is_some_and(|(start, _)| *start <= idx)
}

/// Separate `command` into the text a word scan may read as argv and the
/// here-document BODIES it must read as program text instead (#7266).
///
/// Why: `crate::commands::pm_guard_secret_read` scans every word of a command
/// for a secret-bearing filename, and it scanned here-document bodies too. A
/// body is stdin data — `cat >> verb.rs <<'RSEOF'` carrying `struct VerbStub {`
/// opens no file the body names — but the scan read `{` as a path word, the
/// shared brace expander cannot resolve a lone `{`, and the guard fails CLOSED
/// on that, so writing ordinary Rust denied with "naming `{` in a `cat`
/// command is refused". [`super::has_file_write_redirection`] already frames
/// bodies through [`HeredocBodies`]; this is the same framing, one
/// implementation, for the second scanner.
/// What: replaces the bytes of every `data_spans` body with spaces, keeping
/// `\n` so the operator line, the terminator line, every byte offset and the
/// whole segment structure survive unchanged, and returns those bodies' text
/// beside it. A body whose operator line names a shell ([`line_runs_a_shell`])
/// stays in place, because it IS shell source and its own segments must still
/// be classified. A scan that claimed nothing returns `command` unchanged and
/// no bodies, so an unparsable here-document keeps the whole pre-#7266 scan.
/// Test: `splits_a_heredoc_body_out_of_the_argv_text`,
/// `leaves_a_shell_heredoc_body_in_the_argv_text`,
/// `splits_nothing_without_a_heredoc`.
pub(crate) fn split_heredoc_bodies(command: &str) -> (String, Vec<String>) {
    let spans: Vec<(usize, usize)> = data_bodies(command).iter().map(|b| b.span).collect();
    let texts = spans
        .iter()
        .map(|&(s, e)| command[s..e].to_string())
        .collect();
    (blank_spans(command, &spans), texts)
}

/// Every here-document body in `command` that is stdin data rather than shell
/// source, in order (#8756).
///
/// Test: `data_bodies_record_whether_the_delimiter_was_quoted`.
pub(crate) fn data_bodies(command: &str) -> Vec<DataBody> {
    HeredocBodies::scan(command).data
}

/// Whether the line `(start, end)` ends in a `\`-newline continuation: an odd
/// run of `\` before its newline, outside single quotes (#9180). With no
/// whole-command quote map the line's own is used.
fn continues(command: &str, (start, end): (usize, usize), quotes: Option<&QuoteScan>) -> bool {
    let bytes = &command.as_bytes()[start..end];
    let run = bytes.iter().rev().take_while(|b| **b == b'\\').count();
    if run.is_multiple_of(2) || end >= command.len() {
        return false;
    }
    match quotes {
        Some(quotes) => !quotes.balanced || quotes.allows_substitution(end - 1),
        None => {
            let own = QuoteScan::new(&command[start..end]);
            !own.balanced || own.allows_substitution(bytes.len() - 1)
        }
    }
}

/// Whether the continuation ending the line at `end` joins a `<` to a `<`,
/// which makes a `<<` or `<<<` the line-by-line scan never sees (#9180).
fn fuses_a_redirect(command: &str, end: usize) -> bool {
    let bytes = command.as_bytes();
    let before = bytes[..end].iter().rev().find(|b| **b != b'\\');
    before == Some(&b'<') && bytes.get(end + 1) == Some(&b'<')
}

/// Whether the operator line `(start, end)` carries an unquoted `#`, which
/// may open a comment the shell ends at the first newline (#9180).
fn has_comment_mark(
    command: &str,
    (start, end): (usize, usize),
    quotes: Option<&QuoteScan>,
) -> bool {
    let own;
    let (quotes, offset) = match quotes {
        Some(quotes) => (quotes, start),
        None => {
            own = QuoteScan::new(&command[start..end]);
            (&own, 0)
        }
    };
    command.as_bytes()[start..end]
        .iter()
        .enumerate()
        .any(|(i, b)| *b == b'#' && quotes.is_unquoted(offset + i))
}

/// `command` with every byte inside `spans` replaced by a space, newlines kept,
/// so every byte offset survives (#7266, #8756).
pub(crate) fn blank_spans(command: &str, spans: &[(usize, usize)]) -> String {
    let mut bytes = command.as_bytes().to_vec();
    for &(start, end) in spans {
        for byte in &mut bytes[start..end] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Half-open `[start, end)` byte ranges of each line, newline excluded.
fn line_spans(command: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = 0;
    for (idx, byte) in command.bytes().enumerate() {
        if byte == b'\n' {
            spans.push((start, idx));
            start = idx + 1;
        }
    }
    spans.push((start, command.len()));
    spans
}

/// The command's lines indexed by text, to ask whether an arithmetic `<<`'s
/// word could end a body (#9720).
///
/// Why: [`body_span`] compared each such `<<` with every later line, so a
/// line of shifts above many lines cost shifts x lines: 4.7 s for 5 000
/// shifts over 50 000 lines on EVO, per scan.
/// What: the last line index holding each text, as is and with leading tabs
/// dropped. [`LineIndex::ends_from`] answers what [`body_span`] answers for a
/// quoted delimiter, which reads no continuation: whether a line from `from`
/// on is the word — or, last of all, the word with a trailing `\r` dropped.
/// Test: `heredoc_bodies_check_arithmetic_shifts_in_linear_work_9720`,
/// `heredoc_scan_matches_the_pre_9720_golden_table`.
struct LineIndex<'a> {
    exact: HashMap<&'a str, usize>,
    untabbed: HashMap<&'a str, usize>,
    last: Option<&'a str>,
    count: usize,
}

impl<'a> LineIndex<'a> {
    fn new(command: &'a str, lines: &[(usize, usize)]) -> Self {
        charge(Site::AmbiguousEnd, lines.len());
        let mut index = Self {
            exact: HashMap::new(),
            untabbed: HashMap::new(),
            last: lines.last().map(|(s, e)| &command[*s..*e]),
            count: lines.len(),
        };
        for (at, (start, end)) in lines.iter().enumerate() {
            let text = &command[*start..*end];
            index.exact.insert(text, at);
            index.untabbed.insert(text.trim_start_matches('\t'), at);
        }
        index
    }

    /// Whether a line at index `from` or later ends `delimiter`'s body.
    fn ends_from(&self, from: usize, delimiter: &Delimiter) -> bool {
        charge(Site::AmbiguousEnd, 1);
        debug_assert!(delimiter.quoted, "an ambiguous word is read quoted");
        let (lines, last) = if delimiter.strip_tabs {
            (
                &self.untabbed,
                self.last.map(|t| t.trim_start_matches('\t')),
            )
        } else {
            (&self.exact, self.last)
        };
        let word = delimiter.word.as_str();
        lines.get(word).is_some_and(|at| *at >= from)
            || (from < self.count && last == Some(word.trim_end_matches('\r')))
    }
}

/// One located here-document body.
struct Body {
    /// Half-open body range, terminator line excluded.
    span: (usize, usize),
    /// End of the terminator line, its own newline excluded (#6946).
    frame_end: usize,
    /// Line index the next body on the same operator line starts from.
    next_line: usize,
}

/// The body for one delimiter, starting at line `from`.
///
/// What: `Ok(None)` when no later line consists solely of the delimiter word
/// (with leading tabs allowed under `<<-`) — the caller then claims nothing.
/// #9180: in an unquoted body the shell joins a `\`-newline continuation
/// before it compares a line with the word, so `a\`, `EOF` does not end the
/// body and `\`, `EOF` may. Where the joined and the line-by-line reading
/// disagree on a line, `Err` — the scan cannot place the body's end.
/// #9180 critic: the logical line is kept only while it could still equal
/// the word ([`Logical`]), so a long continued run scans in linear time.
/// Test: `heredoc_bodies_claim_nothing_when_unterminated`,
/// `heredoc_bodies_refuse_a_continuation_they_cannot_place_9180`,
/// `heredoc_bodies_scan_a_long_continued_body_in_linear_time_9180`.
fn body_span(
    command: &str,
    lines: &[(usize, usize)],
    from: usize,
    delimiter: &Delimiter,
) -> Result<Option<Body>, Abandon> {
    let Some(&(body_start, _)) = lines.get(from) else {
        return Ok(None);
    };
    let ends = |text: &str, last| is_terminator(text, &delimiter.word, delimiter.strip_tabs, last);
    // The logical line so far, `\`-newline removed, while one is continuing.
    let mut logical: Option<Logical> = None;
    for (index, (start, end)) in lines.iter().enumerate().skip(from) {
        let last = index + 1 == lines.len();
        let text = &command[*start..*end];
        let whole = logical.take().map(|head| head.join(text, delimiter));
        if let Some(whole) = &whole
            && ends(text, last) != whole.text.as_deref().is_some_and(|w| ends(w, last))
        {
            return Err(Abandon::Delimiter);
        }
        if ends(text, last) {
            return Ok(Some(Body {
                span: (body_start, *start),
                frame_end: *end,
                next_line: index + 1,
            }));
        }
        if !delimiter.quoted && odd_trailing_backslashes(text) {
            let mut whole = whole.unwrap_or_else(|| {
                Logical {
                    text: Some(String::new()),
                }
                .join(text, delimiter)
            });
            if let Some(kept) = &mut whole.text {
                // Drop the `\` whose newline the shell removes.
                kept.pop();
            }
            logical = Some(whole);
        }
    }
    Ok(None)
}

/// A continued body line as [`body_span`] compares it with a delimiter word
/// (#9180): `None` once it is longer than the word with leading `<<-` tabs
/// dropped, since appending only lengthens it and it can never match.
struct Logical {
    text: Option<String>,
}

impl Logical {
    /// `self` followed by the line `text`, kept to at most one byte past the
    /// word, so no line is copied whole.
    fn join(self, text: &str, delimiter: &Delimiter) -> Self {
        let Some(mut head) = self.text else {
            return self;
        };
        let text = if delimiter.strip_tabs && head.is_empty() {
            text.trim_start_matches('\t')
        } else {
            text
        };
        if head.len() + text.len() > delimiter.word.len() + 1 {
            return Self { text: None };
        }
        head.push_str(text);
        Self { text: Some(head) }
    }
}

/// Whether `text` ends in an odd run of `\`, so its newline is a continuation.
fn odd_trailing_backslashes(text: &str) -> bool {
    text.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

/// Whether `line`, newline excluded, ends a body whose delimiter is `word`.
///
/// What: an exact match after `<<-` strips leading tabs. A `\r` is not
/// trimmed (#9150): bash 3.2 and zsh 5.9 keep a CRLF line's `\r` in the
/// delimiter word and in the terminator line alike, so `EOF\r` ends an
/// `EOF\r` body and never an `EOF` one. The one exception is the `last` line
/// of the text, which a caller's `trim()` may have cut from `EOF\r` to `EOF`:
/// no line follows it, so ending the body there leaves nothing hidden.
/// Test: `heredoc_bodies_read_a_crlf_heredoc_as_the_shell_does`,
/// `credential_print_tests::denies_a_body_behind_a_refused_delimiter`.
pub(super) fn is_terminator(line: &str, word: &str, strip_tabs: bool, last: bool) -> bool {
    let line = if strip_tabs {
        line.trim_start_matches('\t')
    } else {
        line
    };
    line == word || (last && line == word.trim_end_matches('\r'))
}

#[cfg(test)]
#[path = "heredoc_tests.rs"]
mod tests;

// #9720: the pre-fix verdicts the linear-time rewrite must keep.
#[cfg(test)]
#[path = "heredoc_golden_tests.rs"]
mod golden_tests;
