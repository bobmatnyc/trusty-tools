//! Every file a `Bash` command would write, for the main-checkout write
//! boundary (#7399, #8468 option B, #8730).
//!
//! Why (#8730): the boundary read a segment's write only from a `>` redirect
//! or a git write option, off segment text cut on composition operators. Three
//! shapes wrote past it: `tee <path>` names its file as an ordinary argument;
//! a write inside a subshell `( … )` or a command substitution `$(…)` reached
//! the redirect scan with the closing `)` glued to its target (`src/lib.rs)`),
//! which no extension check reads as source; and a `$(…)` inside double quotes
//! was never scanned, because the quote map calls its bytes quoted.
//! What: [`shell_write_targets`] lifts every live substitution and subshell
//! body out of the command ([`lift_bodies`]), judges each body as a command of
//! its own, and reads the remaining outer text segment by segment
//! ([`segment_write_targets`]) for redirects, a git write option and `tee`
//! operands. A body it cannot delimit, a `tee` it cannot tokenize, nesting past
//! [`MAX_SUBSTITUTION_DEPTH`] and an unlexable `sh -c` wrapper are each an
//! [`UnplaceableWrite`]: the boundary cannot place that write, so it refuses
//! it (fail closed). Bash rejects every one of those shapes as a syntax error
//! except the depth cap, so the refusal costs no command that would have run.
//! #12431: each `$(…)` and backtick in an UNQUOTED-delimiter here-document
//! body runs in bash, so it is lifted as a body too, and one that never closes
//! is refused. Residual: a `case … in x)` arm inside a substitution closes it
//! early. The write
//! boundary's module doc lists the writers no rule here detects.
//! #12419: the write readers ([`write_segments_map`]) blank each quoted
//! here-document data body and its terminator, and join `\`-newline
//! continuations, before reading. #13057: an UNQUOTED-delimiter data body is
//! blanked too, once its `$( … )` and backticks are lifted from the original
//! text, so its prose apostrophe no longer reads as a quote.
//! #13057: the write readers keep a `\`-escaped `;`, `&` or `|` inside its
//! word ([`segments_past_escapes`]) and join a segment's trailing
//! `\`-newline before trimming it.
//! Test: `write_targets_*` below; end to end in `pm_guard_write_boundary`'s
//! `denies_a_tee_write_in_a_main_checkout` and its siblings.

use std::borrow::Cow;
use std::collections::HashSet;

use super::bash_tokens::{RedirectRole, redirect_role, tokenize};
use super::body_reading::{self, keep};
use super::brace_bodies;
use super::continuation;
use super::credential_print::heredoc_operators;
use super::heredoc::scan_work::{Site, charge};
use super::heredoc::{DataBody, HeredocBodies, split_heredoc_bodies};
use super::heredoc_cut::{cut_heredocs, past_lifted_body};
use super::heredoc_line::line_runs_a_shell;
use super::substitutions::{Substitution, expanding_heredoc_substitutions};
use super::write_verbs;
use super::{
    MAX_SUBSTITUTION_DEPTH, scan_file_write_redirects, shell_lex, split_shell_segments_raw,
};
use crate::commands::hook_rewrite::{first_command_token, strip_wrapper_prefix};

/// What about a write kept the guard from placing its target (#8730).
///
/// The write boundary quotes it in the deny, so it names the parse problem.
pub(crate) type UnplaceableWrite = &'static str;

const UNBALANCED_BODY: UnplaceableWrite =
    "a subshell `(`, command substitution `$(`/backtick or process substitution that never closes";
const TOO_DEEP: UnplaceableWrite = "substitutions or wrappers nested deeper than the guard follows";
const UNLEXABLE_TEE: UnplaceableWrite = "a `tee` whose arguments do not lex";
const UNLEXABLE_WRAPPER: UnplaceableWrite =
    "an `sh -c`/`bash -c`/`env -S`/`xargs` wrapper whose inner command does not lex";

/// Every file `command` would write, one entry per positively named write.
///
/// Why (#7399, #8468 option B, #8730): the boundary asks WHERE a write lands,
/// so it needs each file a command names as a write, from every segment and
/// every nested body — not only the first. A redirect, a git write option and
/// a `tee` operand each NAME the file created, and so (#7228) do a copy verb's
/// destination, `dd of=` and a `sed -i` file operand; a plain sed/awk trailing
/// token stays out because a read occupies that same position. No target is
/// ever resolved against a directory a `cd` moved to (#8468; following `cd`
/// is #8704).
/// What: [`targets_at`] from depth 0, reading each segment with
/// [`segment_write_targets`] then [`write_verbs::verb_write_targets`];
/// `is_dir` answers whether a bare copy destination is an existing directory.
/// `Ok(empty)` when nothing names a write. `Err` when a write-bearing
/// construct cannot be parsed; the caller denies.
/// Test: `shell_write_targets_reads_redirects_and_git_output`,
/// `shell_write_targets_collects_every_segments_write`,
/// `write_targets_read_tee_substitution_and_subshell_writes`,
/// `write_targets_refuse_what_they_cannot_place`,
/// `write_targets_read_cp_and_mv_destination`.
pub(crate) fn shell_write_targets(
    command: &str,
    is_dir: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, UnplaceableWrite> {
    // #7228: the boundary alone reads copy verbs; `segment_write_targets` stays
    // the classifier `anchor_verbs` and `extract_shell_edit_target` share.
    // #12419: the write readers see quoted here-document prose blanked.
    write_segments_map(command, &|segment| {
        let mut out = segment_write_targets(segment)?;
        out.extend(write_verbs::verb_write_targets(segment, is_dir)?);
        Ok(out)
    })
}

/// `per_segment` over every segment of `command`, at every nesting depth.
///
/// Why (#8878): the trust-anchor rule reads more write shapes per segment than
/// the write boundary does, and must reach the same nested bodies.
/// What: [`targets_at`] from depth 0 with `per_segment`; its results in order.
/// Test: `anchor_verbs_reach_a_nested_body` (`pm_guard_trust_anchor_tests.rs`).
pub(crate) fn shell_segments_map<T>(
    command: &str,
    per_segment: &dyn Fn(&str) -> Result<Vec<T>, UnplaceableWrite>,
) -> Result<Vec<T>, UnplaceableWrite> {
    targets_at(command, 0, per_segment, false, &mut Walk::default())
}

/// [`shell_segments_map`] for a reader of WRITES (#12419): each
/// here-document data body and its terminator line are blanked first
/// ([`blank_data_bodies`], #13057: unquoted ones too), and each segment is read with its live
/// `\`-newline continuations removed, as bash removes them. #12431: each
/// `$( … )` and backtick of an unquoted-delimiter body is read as a body.
///
/// Why: the egress readers walk `shell_segments_map` and read an interpreter's
/// body as its program, so only the write readers drop the prose.
/// Test: `write_targets_read_past_a_quoted_heredoc_body_12419`,
/// `heredoc_prose_with_an_apostrophe_is_allowed_12419`.
pub(crate) fn write_segments_map<T>(
    command: &str,
    per_segment: &dyn Fn(&str) -> Result<Vec<T>, UnplaceableWrite>,
) -> Result<Vec<T>, UnplaceableWrite> {
    targets_at(command, 0, per_segment, true, &mut Walk::default())
}

/// Every text [`write_segments_map`] reads as a command: `command`, each
/// wrapper's string and each lifted body (#13972). `None` when it refuses.
/// Test: `a_qualifier_in_text_a_shell_runs_is_unseen_code_13972`.
pub(super) fn write_texts(command: &str) -> Option<Vec<String>> {
    let mut walk = Walk::default();
    let read = targets_at::<()>(command, 0, &|_| Ok(Vec::new()), true, &mut walk);
    read.ok().map(|_| walk.texts)
}

/// What one top-level [`targets_at`] call has read.
#[derive(Default)]
struct Walk {
    /// Every body text walked; a repeat is skipped, as a text yields the same
    /// results at any depth.
    judged: HashSet<String>,
    /// #13972: every text read, in order.
    texts: Vec<String>,
}

/// [`shell_segments_map`] at one nesting depth: the outer text's segments,
/// each wrapper's inner command, then each lifted body. `writes` selects
/// [`write_segments_map`]'s reading; `walk` is shared by the whole call.
fn targets_at<T>(
    command: &str,
    depth: usize,
    per_segment: &dyn Fn(&str) -> Result<Vec<T>, UnplaceableWrite>,
    writes: bool,
    walk: &mut Walk,
) -> Result<Vec<T>, UnplaceableWrite> {
    charge(Site::JudgedBody, 1);
    if depth > MAX_SUBSTITUTION_DEPTH {
        return Err(TOO_DEEP);
    }
    walk.texts.push(command.to_owned());
    let heredocs = HeredocBodies::scan(command);
    // #12419: here-document prose is blanked before quotes are read;
    // offsets are kept, so the original's scan still frames the shell bodies.
    // #13057: an unquoted body's substitutions are read from `command` below.
    let text = if writes {
        blank_data_bodies(command, &heredocs)
    } else {
        Cow::Borrowed(command)
    };
    let (outer, mut bodies) = lift_bodies(&text, &heredocs)?;
    // #12431: an unquoted body's substitutions run before any program reads
    // the body, so each is judged as a command; one that never closes refuses.
    // Only the write readers: the egress readers pin this as a residual.
    let expanded = if writes {
        expanding_heredoc_substitutions(command, &heredocs)
    } else {
        Vec::new()
    };
    for substitution in expanded {
        match substitution {
            Substitution::Closed(body) => bodies.push(body),
            Substitution::Unclosed(_) => return Err(UNBALANCED_BODY),
        }
    }
    let mut out = Vec::new();
    // #13057: the write readers keep a `\`-escaped `;`, `&` or `|` in its word.
    let segments = if writes {
        segments_past_escapes(&outer)
    } else {
        split_shell_segments_raw(&outer)
    };
    // #14108: a body behind `repeat 2 {`, `f() {` and the like is judged too.
    let segments = brace_bodies::with_bodies(&outer, segments);
    for raw in segments {
        // #12419: bash removes a `\`-newline before it splits words.
        // #13057: join before trimming, so a segment that ends in `\`-newline
        // (`cp a b \`, newline, `&& …`) loses the pair rather than keeping a
        // lone `\` no tokenizer reads.
        let joined = writes.then(|| continuation::joined(raw)).flatten();
        let joined = joined.as_deref().map(str::trim);
        let segment = joined.unwrap_or(raw.trim());
        // #13972: a shell's body is lifted, so its operator opens nothing.
        let past = writes.then(|| past_lifted_body(segment, &heredocs));
        let segment = past.as_deref().unwrap_or(segment);
        out.extend(keep(per_segment(segment))?);
        match shell_lex::wrapped_command(segment) {
            shell_lex::WrappedCommand::Inner(mut inner) => {
                // An `env -S` string opens with more of `env`'s own options.
                if writes && inner.trim_start().starts_with('-') {
                    inner.insert_str(0, "env ");
                }
                let found = targets_at(&inner, depth + 1, per_segment, writes, walk);
                out.extend(keep(found)?);
            }
            shell_lex::WrappedCommand::Unlexable if !body_reading::reads_bodies() => {
                return Err(UNLEXABLE_WRAPPER);
            }
            shell_lex::WrappedCommand::Unlexable | shell_lex::WrappedCommand::None => {}
        }
    }
    for body in bodies {
        // #12431: a shell-run body's `$( )` is reached both by lifting the
        // body and by the expanded route; judge each text once per call.
        if !walk.judged.insert(body.clone()) {
            continue;
        }
        let found = targets_at(&body, depth + 1, per_segment, writes, walk);
        out.extend(keep(found)?);
    }
    Ok(out)
}

/// `command`'s segments, each one cut at a `\`-escaped `;`, `&` or `|` joined
/// to the segment after it (#13057).
///
/// Why: bash reads `sed -n 1p\;5p` as one `sed` word `1p;5p`. The segment
/// splitter cut it at the `;`, and the `sed -n 1p\` it left would not lex, so
/// the write readers refused the command as an unlexable verb.
/// What: when the quotes balance, a segment that ends in an odd run of `\`
/// and was cut at a one-byte `;`, `&` or `|` runs on through the next
/// segment. A two-byte cut (`\&&`, `\||`) is left alone: bash ends the word
/// at the escaped byte and reads the second as an operator. Only the write
/// readers and the delete rule's `find -exec` check join; every other rule
/// keeps the splitter's reading.
/// Test: `an_escaped_separator_is_one_word_13057`,
/// `an_escaped_separator_and_a_continued_chain_are_allowed_13057`.
pub(super) fn segments_past_escapes(command: &str) -> Vec<&str> {
    let raw = split_shell_segments_raw(command);
    if !command.contains('\\') || !shell_lex::QuoteScan::new(command).balanced {
        return raw;
    }
    let bytes = command.as_bytes();
    let base = command.as_ptr() as usize;
    let span = |s: &str| {
        let at = s.as_ptr() as usize - base;
        (at, at + s.len())
    };
    let mut out: Vec<&str> = Vec::with_capacity(raw.len());
    let mut open: Option<usize> = None;
    for (n, seg) in raw.iter().enumerate() {
        let (start, end) = span(seg);
        let from = open.take().unwrap_or(start);
        let escaped = seg.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1;
        let one_byte_cut = raw.get(n + 1).is_some_and(|next| span(next).0 == end + 1);
        if escaped && one_byte_cut && bytes.get(end).is_some_and(|b| b";&|".contains(b)) {
            open = Some(from);
            continue;
        }
        out.push(&command[from..end]);
    }
    out
}

/// `command` with each here-document data body blanked.
///
/// Why (#12419): [`close_of`] and each segment's tokenizer read quotes, and a
/// body is not shell text. An apostrophe in the prose of `$(cat <<'EOF' …)`
/// read as an unclosed quote, so the lifter refused the command; a body after
/// a pipe (`cmd <<'EOF' | sed -n 1p`) sat in the `sed` segment, which then
/// failed to tokenize and was refused as an unlexable verb.
/// What: every body [`HeredocBodies::data`] lists, and its terminator line,
/// is replaced by spaces, newlines and offsets kept, and its operator marked
/// as read so no later scan finds it open (#13972, [`cut_heredocs`]). The
/// terminator goes too: left in place it reads as one more operand of a later
/// pipe stage (`cmd <<'EOF' | cp a X` read `EOF` as the destination). A shell-run body is shell source and stays. #13057: an
/// unquoted-delimiter body goes too: [`targets_at`] reads its `$( … )` and
/// backticks from the original text, and the rest of it is data, so `Bob's`
/// there no longer opens a quote. #13057: so does a claimed body the scan
/// gave a shell only because an EARLIER command on its operator line names
/// one ([`owner_runs_a_shell`]: `$D a; cat >> f <<E`). A command the scan
/// cannot frame is returned unchanged.
/// Test: `heredoc_prose_with_an_apostrophe_is_allowed_12419`,
/// `a_heredoc_beside_an_anchor_write_is_still_denied_12419`,
/// `write_targets_read_past_a_quoted_heredoc_body_12419`,
/// `an_unquoted_heredoc_body_with_an_apostrophe_is_allowed_13057`.
pub(super) fn blank_data_bodies<'a>(command: &'a str, heredocs: &HeredocBodies) -> Cow<'a, str> {
    let data = heredocs.data();
    let ops = (heredocs.bodies().len() > data.len()).then(|| heredoc_operators(command));
    let misread = |body: &&DataBody| {
        let ((start, end), Some(ops)) = (body.operator_line, &ops) else {
            return false;
        };
        heredocs.contains(body.span.0)
            && !data.iter().any(|d| d.span == body.span)
            && ops
                .iter()
                .find(|(at, _)| (start..end).contains(at))
                .is_some_and(|&(at, _)| !owner_runs_a_shell(&command[start..end], at - start))
    };
    let cut: Vec<&DataBody> = data
        .iter()
        .chain(heredocs.bodies().iter().filter(misread))
        .collect();
    if cut.is_empty() {
        Cow::Borrowed(command)
    } else {
        Cow::Owned(cut_heredocs(command, cut))
    }
}

/// Whether a shell can read the body of the `<<` at byte `op_at` of operator
/// `line`, judging only the command that owns it and what it pipes to (#13057).
///
/// Why: [`line_runs_a_shell`] reads every word of the line, so in
/// `bash x.sh "a (b)"; cat > f <<'E'` or `$D a; cat >> f <<E` the `cat` body
/// was taken for shell source, lifted as a command by the write readers, and
/// its prose (`Bob's`, a backtick) refused as a body that never closes.
/// What: [`line_runs_a_shell`] on `line` from just past the last `;`, `&`,
/// `|`, `&&` or `||` before `op_at` that sits outside quotes, parentheses and
/// backticks. On the whole `line` when the quotes, parentheses or backticks
/// before `op_at` do not close, when the text up to it defines a function
/// (`()`, `function`), or when a word between it and `op_at` ends a compound
/// command (`}`, `done`, `fi`, `esac`), whose body may run a shell on this
/// stdin, or when a `$(` or backtick sits inside `"…"` before it. Only the
/// write readers ask this; [`HeredocBodies`] keeps the line.
/// Test: `an_earlier_command_on_the_operator_line_runs_no_body_13057`,
/// `a_separator_in_a_quoted_substitution_keeps_the_body_live_13057`.
fn owner_runs_a_shell(line: &str, op_at: usize) -> bool {
    line_runs_a_shell(owner_part(line, op_at))
}

/// The tail of `line` [`owner_runs_a_shell`] reads.
fn owner_part(line: &str, op_at: usize) -> &str {
    let bytes = line.as_bytes();
    let (mut quote, mut depth, mut tick, mut cut, mut i) = (0u8, 0usize, false, 0, 0);
    while i < op_at.min(bytes.len()) {
        let b = bytes[i];
        match (quote, b) {
            (b'\'', b'\'') | (b'"', b'"') => quote = 0,
            (b'\'', _) => {}
            (_, b'\\') => i += 1,
            // #13057 (critic): a substitution in `"…"` opens its own quotes,
            // which this flat scan cannot follow; keep the whole line.
            (b'"', b'`') => return line,
            (b'"', b'$') if bytes.get(i + 1) == Some(&b'(') => return line,
            (b'"', _) => {}
            (_, b'\'' | b'"') => quote = b,
            (_, b'`') => tick = !tick,
            (_, b'(') => depth += 1,
            (_, b')') if depth == 0 => return line,
            (_, b')') => depth -= 1,
            (_, b';' | b'&' | b'|') if depth == 0 && !tick => {
                let redirect = i > 0 && matches!(bytes[i - 1], b'>' | b'<')
                    || b == b'&' && bytes.get(i + 1) == Some(&b'>');
                if !redirect {
                    cut = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    let (before, owner) = (&line[..cut], &line[cut..op_at.min(line.len())]);
    let defines = before.contains("function")
        || before
            .match_indices('(')
            .any(|(at, _)| before[at + 1..].trim_start().starts_with(')'));
    let closes = owner
        .split(|c: char| c.is_whitespace() || ";&|".contains(c))
        .any(|word| matches!(word, "}" | "done" | "fi" | "esac"));
    if quote != 0 || depth != 0 || tick || defines || closes {
        return line;
    }
    &line[cut..]
}

/// The files ONE command segment names as writes.
///
/// Why: [`super::extract_shell_edit_target`] and [`shell_write_targets`] ask
/// the same question of a segment and must not drift apart.
/// What: every redirect target ([`scan_file_write_redirects`]) that names a
/// token and is not a `>(…)` process substitution, the file a git write option
/// names ([`shell_lex::git_file_write_target`]), and every `tee` operand
/// ([`tee_targets`]). A git write with no readable path yields nothing here;
/// `classify_bash_segment` still denies it for the PM.
/// Test: `shell_write_targets_reads_redirects_and_git_output`,
/// `write_targets_reads_every_redirect_of_a_segment`.
pub(super) fn segment_write_targets(segment: &str) -> Result<Vec<String>, UnplaceableWrite> {
    let mut out = segment_redirect_targets(segment);
    out.extend(segment_program_targets(segment)?);
    Ok(out)
}

/// The redirect targets of [`segment_write_targets`]: the shell's own writes.
/// #13972: a wrapper's directory (`env -C DIR`) does not place them.
pub(super) fn segment_redirect_targets(segment: &str) -> Vec<String> {
    if segment.is_empty() {
        return Vec::new();
    }
    scan_file_write_redirects(segment)
        .into_iter()
        // #8730: `>(…)` is a process substitution, whose body is lifted.
        .filter(|target| !target.is_empty() && !target.starts_with('('))
        .collect()
}

/// The rest of [`segment_write_targets`]: the files the segment's program
/// writes (a git write option, `tee` operands). #13972: a wrapper's
/// directory places these.
pub(super) fn segment_program_targets(segment: &str) -> Result<Vec<String>, UnplaceableWrite> {
    let mut out = Vec::new();
    if segment.is_empty() {
        return Ok(out);
    }
    if first_command_token(segment).as_deref() == Some("git")
        && let Some(target) = shell_lex::git_file_write_target(segment)
        && !target.is_empty()
    {
        out.push(target);
    }
    out.extend(tee_targets(segment)?);
    Ok(out)
}

/// The files a `tee` segment writes (#8730).
///
/// Why: `tee` writes every operand, and none of them is a redirect.
/// What: tokenizes the segment with its here-document bodies blanked
/// ([`split_heredoc_bodies`]), so body prose never reads as an operand; finds
/// the program past env assignments and
/// wrappers ([`strip_wrapper_prefix`]), or — when a wrapper takes a flag, as
/// in `sudo -u x tee f` — the first `tee` word. Every later word is a target
/// except options before `--` and redirect words, which the redirect scan
/// reads. A segment that will not tokenize is an `Err` when its plain
/// whitespace split still names `tee` as the program, and empty otherwise, so
/// here-document prose with an apostrophe is not refused.
/// Test: `write_targets_read_tee_substitution_and_subshell_writes`,
/// `write_targets_refuse_what_they_cannot_place`.
fn tee_targets(segment: &str) -> Result<Vec<String>, UnplaceableWrite> {
    let argv = match tokenize(&split_heredoc_bodies(segment).0) {
        Ok(argv) => argv,
        Err(_) if write_verbs::lead_program_word(segment).as_deref() == Some("tee") => {
            return Err(UNLEXABLE_TEE);
        }
        Err(_) => return Ok(Vec::new()),
    };
    let is_tee = |word: &String| basename(word) == "tee";
    // #13078: past a `case` arm's `pattern)` and a `then`/`else`/`do` head.
    let lead = write_verbs::program_lead(&argv);
    let program = strip_wrapper_prefix(&argv[lead..])
        .map(|at| at + lead)
        .or_else(|| argv.iter().position(is_tee));
    let Some(program) = program.filter(|&at| argv.get(at).is_some_and(is_tee)) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    let mut options = true;
    let mut skip_next = false;
    for word in &argv[program + 1..] {
        if std::mem::take(&mut skip_next) {
            continue;
        }
        if options && word == "--" {
            options = false;
            continue;
        }
        if options && word.starts_with('-') && word.len() > 1 {
            continue;
        }
        match redirect_role(word) {
            RedirectRole::TargetFollows => skip_next = true,
            RedirectRole::Target(_) | RedirectRole::FileDescriptor => {}
            RedirectRole::None => match input_redirect(word) {
                Some(target_follows) => skip_next = target_follows,
                // #8730: never keep the `)` that closes an enclosing body.
                None => out.push(before_unmatched_close(word).to_string()),
            },
        }
    }
    out.retain(|target| !target.is_empty());
    Ok(out)
}

/// A word's program name: past any `/`, without a leading `\` or the `$(`,
/// `(` or backtick of an unlifted body it opens (#8730: `$(tee`).
fn basename(word: &str) -> &str {
    let word = word.trim_start_matches(['$', '(', '`']);
    let word = word.strip_prefix('\\').unwrap_or(word);
    word.rsplit('/').next().unwrap_or(word)
}

/// `word` up to its first `)` that closes no `(` opened inside it — the same
/// paren-aware read `scan_file_write_redirects` gives a redirect target.
fn before_unmatched_close(word: &str) -> &str {
    let mut depth = 0usize;
    for (at, c) in word.char_indices() {
        match c {
            '(' => depth += 1,
            ')' if depth == 0 => return &word[..at],
            ')' => depth -= 1,
            _ => {}
        }
    }
    word
}

/// `Some(true)` for a bare input redirect (`<`, `<<`, `<<<`, `<<-`) whose
/// source is the next word, `Some(false)` for one carrying it (`<in`,
/// `<<EOF`, `<()`), `None` for any other word.
// #8878: shared with `anchor_verbs`, which drops redirect words from operands.
pub(super) fn input_redirect(word: &str) -> Option<bool> {
    let after = word
        .trim_start_matches(|c: char| c.is_ascii_digit())
        .strip_prefix('<')?;
    Some(after.trim_start_matches(['<', '-']).is_empty())
}

/// Split `command` into its outer text and the bodies of its live subshells
/// and substitutions (#8730).
///
/// What: [`lift`] with quote tracking. When the command ends inside an open
/// quote — a syntax error, or here-document prose with an apostrophe the
/// here-document scan could not frame — the quote map is untrustworthy, so it
/// lifts again with every opener live and an unclosed one left in place:
/// that pass detects conservatively and never refuses on prose.
fn lift_bodies(
    command: &str,
    heredocs: &HeredocBodies,
) -> Result<(String, Vec<String>), UnplaceableWrite> {
    match lift(command, true, heredocs) {
        Lifted::Done(outer, bodies) => Ok((outer, bodies)),
        Lifted::Unbalanced => Err(UNBALANCED_BODY),
        Lifted::OpenQuote => match lift(command, false, heredocs) {
            Lifted::Done(outer, bodies) => Ok((outer, bodies)),
            Lifted::Unbalanced | Lifted::OpenQuote => Err(UNBALANCED_BODY),
        },
    }
}

/// [`lift`]'s three outcomes.
enum Lifted {
    Done(String, Vec<String>),
    Unbalanced,
    OpenQuote,
}

/// Quote state while scanning.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Quote {
    None,
    Single,
    Double,
}

/// One left-to-right pass: copy `command` to the outer text, replacing each
/// live body with nothing so its delimiters (`$()`, `()`, ``` `` ```) remain.
///
/// What: lifts a here-document body its operator line hands to a shell as one
/// body, and skips a data body, `\`-escaped bytes and a `#` comment to the
/// end of its line. With `quotes`,
/// tracks `'`/`"`: `$(` and a backtick open a body outside single quotes,
/// `(`, `<(` and `>(` only outside every quote, and an unclosed opener is
/// [`Lifted::Unbalanced`]. Without `quotes`, every opener is live and an
/// unclosed one is left in the outer text.
fn lift(command: &str, quotes: bool, heredocs: &HeredocBodies) -> Lifted {
    let bytes = command.as_bytes();
    // #9699 (c): `close_of` per unclosed `(` scanned to the end each time.
    let parens = (!quotes).then(|| ParenCloses::scan(bytes));
    let (mut outer, mut bodies) = (String::with_capacity(command.len()), Vec::new());
    let (mut quote, mut copied, mut i) = (Quote::None, 0, 0);
    while i < bytes.len() {
        if heredocs.contains(i) {
            // #8730: a body handed to a shell (`bash <<'EOF'`) is shell source,
            // so it is lifted whole and judged as a command; a data body is
            // skipped.
            if let Some(end) = heredocs.shell_body_starting_at(i) {
                outer.push_str(&command[copied..i]);
                bodies.push(command[i..end].to_string());
                copied = end;
                i = end;
                continue;
            }
            i += 1;
            continue;
        }
        let b = bytes[i];
        if quote == Quote::Single {
            quote = if b == b'\'' { Quote::None } else { quote };
            i += 1;
            continue;
        }
        if b == b'\\' {
            i += 2;
            continue;
        }
        // A comment's `(` or `'` is prose: `ls # see (1` runs `ls`.
        if b == b'#' && quote == Quote::None && starts_a_word(bytes, i) {
            i = command[i..].find('\n').map_or(bytes.len(), |n| i + n);
            continue;
        }
        if quotes && b == b'\'' && quote == Quote::None {
            quote = Quote::Single;
        } else if quotes && b == b'"' {
            quote = if quote == Quote::Double {
                Quote::None
            } else {
                Quote::Double
            };
        }
        let Some(len) = opener_at(bytes, i, quote) else {
            i += 1;
            continue;
        };
        let backtick = bytes[i + len - 1] == b'`';
        let close = match &parens {
            Some(parens) if !backtick => parens.close(i + len),
            _ => close_of(bytes, i + len, backtick, quotes),
        };
        match close {
            Some(close) => {
                outer.push_str(&command[copied..i + len]);
                bodies.push(command[i + len..close].to_string());
                copied = close;
                i = close + 1;
            }
            None if quotes => return Lifted::Unbalanced,
            None => i += len,
        }
    }
    if quote != Quote::None {
        return Lifted::OpenQuote;
    }
    outer.push_str(&command[copied..]);
    Lifted::Done(outer, bodies)
}

/// Whether byte `i` begins a shell word, which is where `#` opens a comment.
fn starts_a_word(bytes: &[u8], i: usize) -> bool {
    i == 0
        || matches!(
            bytes[i - 1],
            b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'('
        )
}

/// The length of a body opener at `i`, when one is live in `quote`.
fn opener_at(bytes: &[u8], i: usize, quote: Quote) -> Option<usize> {
    let next_is_paren = bytes.get(i + 1) == Some(&b'(');
    match bytes[i] {
        b'$' if next_is_paren && substitutes_in(quote) => Some(2),
        b'`' if substitutes_in(quote) => Some(1),
        b'<' | b'>' if next_is_paren && quote == Quote::None => Some(2),
        b'(' if quote == Quote::None => Some(1),
        _ => None,
    }
}

/// Whether a `$(` or backtick opens a substitution in quote state `quote`:
/// everywhere but inside `'…'` (#13057: the one place [`lift`] and
/// [`close_of`] decide it).
fn substitutes_in(quote: Quote) -> bool {
    quote != Quote::Single
}

/// How deep [`close_of`] follows substitutions nested in a body before it
/// gives up and the body counts as unclosed (#13057).
const MAX_CLOSE_NESTING: usize = 64;

/// The index of the byte closing a body that starts at `start`: the matching
/// backtick, or the `)` that returns the paren depth to zero outside quotes.
/// #13057: with `quotes`, a `$(` or backtick inside the body opens a fresh
/// quoting context whose own close is found first, as bash reads it, so
/// `$(grep "x$(cut -d'"' -f2)" f)` closes at its last `)`.
fn close_of(bytes: &[u8], start: usize, backtick: bool, quotes: bool) -> Option<usize> {
    close_nested(bytes, start, backtick, quotes, 0)
}

/// [`close_of`] at substitution nesting `level`.
fn close_nested(
    bytes: &[u8],
    start: usize,
    backtick: bool,
    quotes: bool,
    level: usize,
) -> Option<usize> {
    if level > MAX_CLOSE_NESTING {
        return None;
    }
    let (mut depth, mut quote, mut j) = (1usize, Quote::None, start);
    while j < bytes.len() {
        let b = bytes[j];
        let nests = quotes && substitutes_in(quote);
        match (quote, b) {
            (Quote::Single, b'\'') => quote = Quote::None,
            (Quote::Single, _) => {}
            (_, b'\\') => j += 1,
            (_, b'`') if backtick => return Some(j),
            (_, b'$') if nests && bytes.get(j + 1) == Some(&b'(') => {
                j = close_nested(bytes, j + 2, false, quotes, level + 1)?;
            }
            (_, b'`') if nests => j = close_nested(bytes, j + 1, true, quotes, level + 1)?,
            (Quote::None, b'\'') if quotes => quote = Quote::Single,
            (Quote::None, b'"') if quotes => quote = Quote::Double,
            (Quote::Double, b'"') => quote = Quote::None,
            (Quote::None, b'(') if !backtick => depth += 1,
            (Quote::None, b')') if !backtick => {
                depth -= 1;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// Every answer `close_of(bytes, start, false, false)` gives, from one scan.
///
/// Why (#9699 (c)): [`lift`]'s quote-blind pass asked [`close_of`] once per
/// paren opener, and each unclosed one scanned to the end of input:
/// quadratic, ~3-10 s at 100 KB. This answers every opener in O(log n).
/// What: the paren depth before each byte, and each `)` keyed by the depth
/// before it, escaped bytes skipped. Byte `start - 1` is always the opener's
/// `(`, so a scan from `start` and a scan from 0 skip the same escaped bytes
/// past it, and the close is the first `)` at or past `start` whose depth
/// equals the depth at `start`. Depth stays at 0 on an unmatched `)`.
/// Test: `paren_closes_answer_as_close_of_9699`,
/// `lift_bodies_is_linear_on_an_open_quote_and_many_parens_9699`.
struct ParenCloses {
    /// The depth before each byte, and once more at the end of input.
    depth: Vec<usize>,
    /// Each unescaped `)` as `(depth before it, index)`, sorted.
    closes: Vec<(usize, usize)>,
}

impl ParenCloses {
    fn scan(bytes: &[u8]) -> Self {
        let mut depth = Vec::with_capacity(bytes.len() + 1);
        let (mut closes, mut level, mut j) = (Vec::new(), 0usize, 0);
        while j < bytes.len() {
            depth.push(level);
            match bytes[j] {
                b'\\' if j + 1 < bytes.len() => {
                    depth.push(level);
                    j += 1;
                }
                b'(' => level += 1,
                b')' => {
                    closes.push((level, j));
                    level = level.saturating_sub(1);
                }
                _ => {}
            }
            j += 1;
        }
        depth.push(level);
        closes.sort_unstable();
        Self { depth, closes }
    }

    /// The `)` closing a paren body that starts at `start`, after its `(`.
    fn close(&self, start: usize) -> Option<usize> {
        let level = *self.depth.get(start)?;
        let at = self.closes.partition_point(|&close| close < (level, start));
        self.closes
            .get(at)
            .filter(|&&(found, _)| found == level)
            .map(|&(_, index)| index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(command: &str) -> Vec<String> {
        shell_write_targets(command, &|_| false).unwrap_or_else(|e| panic!("`{command}`: {e}"))
    }

    // #8730: each shape below wrote `src/lib.rs` with no target the boundary
    // could read — `tee` names it as an argument, and the subshell and
    // substitution forms glued `)` to it or hid it inside double quotes.
    #[test]
    fn write_targets_read_tee_substitution_and_subshell_writes() {
        for command in [
            "tee src/lib.rs",
            "echo x | tee src/lib.rs",
            "echo x | tee -a src/lib.rs",
            "echo x | tee -- src/lib.rs",
            "echo x | sudo tee src/lib.rs",
            "echo x | sudo -u root tee src/lib.rs",
            "echo x | tee src/lib.rs > /dev/null",
            "echo x | t'e'e src/lib.rs",
            "echo $(echo x > src/lib.rs)",
            "echo \"$(echo x > src/lib.rs)\"",
            "echo `echo x > src/lib.rs`",
            "echo $(echo x | tee src/lib.rs)",
            "echo $(cd /tmp; echo x > src/lib.rs)",
            "(echo x > src/lib.rs)",
            "( cd /tmp && echo x > src/lib.rs )",
            "(echo x | tee src/lib.rs)",
            "echo x > >(tee src/lib.rs)",
            "sh -c 'echo $(echo x > src/lib.rs)'",
            "echo $(echo $(echo x > src/lib.rs))",
        ] {
            assert!(
                targets(command).contains(&"src/lib.rs".to_string()),
                "`{command}` -> {:?}",
                targets(command)
            );
        }
        assert_eq!(targets("tee a.md b.rs"), vec!["a.md", "b.rs"]);
        assert_eq!(targets("tee -a a.md < in.txt"), vec!["a.md"]);
    }

    // #8730: fail closed. Each shape hides a write the guard cannot place.
    #[test]
    fn write_targets_refuse_what_they_cannot_place() {
        for command in [
            "echo $(echo x > src/lib.rs",
            "(echo x > src/lib.rs",
            "echo `echo x > src/lib.rs",
            "echo x | tee 'src/lib.rs",
        ] {
            assert!(
                shell_write_targets(command, &|_| false).is_err(),
                "{command}"
            );
        }
        let deep = format!("{}echo x > src/lib.rs{}", "$(".repeat(40), ")".repeat(40));
        assert_eq!(shell_write_targets(&deep, &|_| false), Err(TOO_DEEP));
    }

    // #8730: what is not a live body stays out, and nothing here is refused —
    // single quotes, here-document prose, `$((…))` arithmetic.
    #[test]
    fn write_targets_leave_literal_text_alone() {
        for command in [
            "echo '$(echo x > src/lib.rs)'",
            "echo '(tee src/lib.rs)'",
            "cat > notes.md <<'EOF'\nrun $(echo x > src/lib.rs) or (tee src/lib.rs)\nEOF",
            "cat > notes.md <<'EOF'\nit's (open and $(unclosed\nEOF",
            "echo $((1 + 2)) > n.txt",
            "grep -rn tee src/",
            "git log --format='(%h)'",
            "ls # see (1, it's",
            "tee notes.md <<'EOF'\nsrc/lib.rs\nEOF",
        ] {
            let got = targets(command);
            assert!(
                !got.iter().any(|t| t.contains("lib.rs")),
                "`{command}` -> {got:?}"
            );
        }
    }

    // #8730 critic, CRITICAL 1: the `|` of `>|` was cut as a pipe and the
    // target read as empty, so a clobber redirect named no file. zsh (the
    // host shell) also writes through `>>|`, `>!` and `>>!`.
    #[test]
    fn write_targets_read_a_clobber_redirect() {
        for command in [
            "echo x >|src/lib.rs",
            "echo x >| src/lib.rs",
            "echo x >>| src/lib.rs",
            "echo x >! src/lib.rs",
            "echo x >>!src/lib.rs",
            "echo $(echo x >| src/lib.rs)",
        ] {
            assert_eq!(targets(command), vec!["src/lib.rs"], "{command}");
        }
    }

    // #8730 round 3: the byte scanner read every `>&` as a descriptor copy, but
    // `>&word` opens `word` for stdout and stderr (bash), and zsh's `>&|`/`>&!`
    // always open a file. A real descriptor copy still names nothing.
    #[test]
    fn write_targets_read_a_descriptor_redirect_that_names_a_file() {
        for command in [
            "echo x >&src/lib.rs",
            "echo x >& src/lib.rs",
            "echo x >&!src/lib.rs",
            "echo x >&| src/lib.rs",
            "echo x 2>&1 >&src/lib.rs",
            "(echo x >&src/lib.rs)",
        ] {
            assert_eq!(targets(command), vec!["src/lib.rs"], "{command}");
        }
        for command in [
            "cargo test 2>&1",
            "echo x >&2",
            "echo x 2>&-",
            "echo x >& 2",
            "x 1>&2-",
        ] {
            assert_eq!(targets(command), Vec::<String>::new(), "{command}");
        }
    }

    // #8730 critic, CRITICAL 2: a body handed to a shell is shell source, and
    // its substitutions were skipped with the rest of the here-document. A
    // data body stays data.
    #[test]
    fn write_targets_read_a_shell_heredoc_body() {
        for command in [
            "bash <<'EOF'\n$(tee src/lib.rs)\nEOF",
            "bash <<'EOF'\necho $(echo x | tee src/lib.rs)\nEOF",
            "sh <<'EOF'\nsh -c \"$(echo x > src/lib.rs)\"\nEOF",
            "bash <<'EOF'\necho x > src/lib.rs\nEOF",
            "bash <<'EOF'\necho x | tee src/lib.rs\nEOF",
            "zsh <<EOF\necho x >| src/lib.rs\nEOF",
        ] {
            assert!(
                targets(command).contains(&"src/lib.rs".to_string()),
                "`{command}` -> {:?}",
                targets(command)
            );
        }
        let data = "cat <<'EOF' > notes.md\n$(tee src/lib.rs)\nEOF";
        assert_eq!(targets(data), vec!["notes.md"]);
    }

    // #8730 critic, MEDIUM: an operand read without its lifted body keeps no
    // glued `)`. The `a(1).md` row tests `tee_targets` in isolation: through
    // the full pipeline `opener_at` lifts `(1)` as a subshell body first, so
    // the operand reads `a().md` (bash rejects the unquoted shape anyway).
    #[test]
    fn write_targets_strip_a_glued_close_paren_from_a_tee_operand() {
        assert_eq!(
            tee_targets("tee src/lib.rs)"),
            Ok(vec!["src/lib.rs".to_string()])
        );
        assert_eq!(
            tee_targets("$(tee src/lib.rs)"),
            Ok(vec!["src/lib.rs".to_string()])
        );
        assert_eq!(tee_targets("tee a(1).md"), Ok(vec!["a(1).md".to_string()]));
    }

    // #8730: bash opens every redirect of a segment; the first no longer hides
    // the rest.
    #[test]
    fn write_targets_reads_every_redirect_of_a_segment() {
        assert_eq!(
            targets("echo x > notes.md > src/lib.rs"),
            vec!["notes.md", "src/lib.rs"]
        );
        assert_eq!(
            targets("echo x > crates/x/src/$(true)lib.rs"),
            vec!["crates/x/src/$()lib.rs"]
        );
    }

    // #7228: a copy verb names its destination as an ordinary argument, so the
    // boundary read no target from it. Only the destination is a write.
    #[test]
    fn write_targets_read_cp_and_mv_destination() {
        for (command, want) in [
            ("cp a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("mv a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("cp -p -- -a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("sudo cp a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("sudo -u root cp a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("/bin/cp -f a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("\\mv a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("install -m 0644 a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("install -d src/gen", vec!["src/gen"]),
            ("cp -T a.rs src/lib.rs", vec!["src/lib.rs"]),
            (
                "cp a.rs src/lib.rs > log.txt",
                vec!["log.txt", "src/lib.rs"],
            ),
            ("echo $(cp a.rs src/lib.rs)", vec!["src/lib.rs"]),
            ("true && (mv a.rs src/lib.rs)", vec!["src/lib.rs"]),
            ("sh -c 'cp a.rs src/lib.rs'", vec!["src/lib.rs"]),
        ] {
            assert_eq!(targets(command), want, "{command}");
        }
    }

    // #7228: `-t DIR` / `--target-directory` makes every operand a source
    // landing in `DIR` under its own basename.
    #[test]
    fn write_targets_read_cp_t_target_directory() {
        for (command, want) in [
            ("cp -t src a.rs b.rs", vec!["src/a.rs", "src/b.rs"]),
            ("cp --target-directory=src a.rs", vec!["src/a.rs"]),
            ("cp --target-directory src x/a.rs", vec!["src/a.rs"]),
            ("mv -t src/ x/a.rs", vec!["src/a.rs"]),
            ("install -t src -m 644 a.rs", vec!["src/a.rs"]),
            ("cp -vt src -- -a.rs", vec!["src/-a.rs"]),
        ] {
            assert_eq!(targets(command), want, "{command}");
        }
    }

    // #7228: a destination spelled as a directory receives each source under
    // its basename (`--parents` keeps the relative path); several sources
    // each land there.
    #[test]
    fn write_targets_expand_a_directory_destination_with_the_source_basename() {
        for (command, want) in [
            ("cp a.rs b/c.rs out/", vec!["out/a.rs", "out/c.rs"]),
            ("cp ../x/lib.rs .", vec!["./lib.rs"]),
            ("mv a.rs ..", vec!["../a.rs"]),
            ("cp --parents a/b.rs out/", vec!["out/a/b.rs"]),
            ("cp a.rs /", vec!["/a.rs"]),
        ] {
            assert_eq!(targets(command), want, "{command}");
        }
    }

    // #7228: a bare destination the filesystem reports as a directory
    // receives each source under its name; `-T` keeps it the file itself.
    #[test]
    fn write_targets_expand_an_existing_directory_destination() {
        let is_dir = |dest: &str| dest == "out";
        let read = |command: &str| shell_write_targets(command, &is_dir).expect(command);
        assert_eq!(read("cp a.rs x/b.rs out"), vec!["out/a.rs", "out/b.rs"]);
        assert_eq!(read("rsync -a a.rs out"), vec!["out/a.rs"]);
        assert_eq!(read("cp -T a.rs out"), vec!["out"]);
        assert_eq!(read("cp a.rs other"), vec!["other"]);
    }

    // #7228: `dd` writes only the file its `of=` operand names.
    #[test]
    fn write_targets_read_dd_of() {
        assert_eq!(targets("dd if=a.rs of=src/lib.rs bs=1"), vec!["src/lib.rs"]);
        assert_eq!(targets("sudo dd of=src/lib.rs"), vec!["src/lib.rs"]);
        assert_eq!(targets("dd if=src/lib.rs bs=1"), Vec::<String>::new());
    }

    // #7228: GNU `-i`, BSD `-i ''` and `-i.bak`, and `--in-place` each edit
    // every file operand; a `sed` without `-i` only reads.
    #[test]
    fn write_targets_read_sed_i_operands() {
        for command in [
            "sed -i 's/a/b/' src/lib.rs",
            "sed -i '' 's/a/b/' src/lib.rs",
            "sed -i.bak 's/a/b/' src/lib.rs",
            "sed -i .bak 's/a/b/' src/lib.rs",
            "sed -i -e 's/a/b/' -e 's/c/d/' src/lib.rs",
            "sed --in-place 's/a/b/' src/lib.rs",
            "gsed -i 's/a/b/' src/lib.rs",
            "sed -E -i '' -e 's/a/b/' src/lib.rs",
        ] {
            assert!(
                targets(command).contains(&"src/lib.rs".to_string()),
                "`{command}` -> {:?}",
                targets(command)
            );
        }
        assert_eq!(
            targets("sed -i 's/a/b/' src/lib.rs src/main.rs"),
            vec!["src/lib.rs", "src/main.rs"]
        );
        for command in ["sed -n 's/a/b/p' src/lib.rs", "sed 's/a/b/' src/lib.rs"] {
            assert_eq!(targets(command), Vec::<String>::new(), "{command}");
        }
    }

    // #7228: rsync's last operand is the destination; a remote one writes no
    // local file, and an option value is never read as an operand.
    #[test]
    fn write_targets_read_rsync_destination() {
        for (command, want) in [
            ("rsync -av a.rs src/lib.rs", vec!["src/lib.rs"]),
            ("rsync -a a.rs b.rs src/", vec!["src/a.rs", "src/b.rs"]),
            (
                "rsync -av -e ssh --exclude '*.rs' a.rs out/",
                vec!["out/a.rs"],
            ),
            ("rsync -a a.rs out/ --exclude x.rs", vec!["out/a.rs"]),
            ("rsync host:/x/a.rs src/", vec!["src/a.rs"]),
            ("rsync -a -- a.rs src/lib.rs", vec!["src/lib.rs"]),
        ] {
            assert_eq!(targets(command), want, "{command}");
        }
        for command in [
            "rsync a.rs user@host:/srv/src/lib.rs",
            "rsync a.rs rsync://h/m/x.rs",
            "rsync -a src/ out/",
            "rsync src/lib.rs",
        ] {
            assert_eq!(targets(command), Vec::<String>::new(), "{command}");
        }
    }

    // #7228: a source is a read, never a write target — a copy OUT of a
    // checkout names only where it lands.
    #[test]
    fn write_targets_never_name_a_copy_source() {
        for (command, want) in [
            ("cp /main/src/lib.rs ./copy.txt", vec!["./copy.txt"]),
            ("mv src/old.rs notes.md", vec!["notes.md"]),
            ("rsync -a src/lib.rs /tmp/x.rs", vec!["/tmp/x.rs"]),
        ] {
            assert_eq!(targets(command), want, "{command}");
        }
        for command in ["cp a.rs", "mv", "install -m 644", "cp -t", "dd if=a.rs"] {
            assert_eq!(targets(command), Vec::<String>::new(), "{command}");
        }
    }

    // #7228 fail closed: a write verb whose arguments do not lex hides its
    // destination, so — like an unlexable `tee` — it cannot be placed.
    #[test]
    fn write_targets_refuse_a_write_verb_that_does_not_lex() {
        for command in [
            "cp a.rs 'src/lib.rs",
            "mv a.rs \"src/lib.rs",
            "sed -i 's/a/b/ src/lib.rs",
            "dd of='src/lib.rs",
            "rsync a.rs 'src/",
            "install a.rs 'src/lib.rs",
        ] {
            assert!(
                shell_write_targets(command, &|_| false).is_err(),
                "{command}"
            );
        }
    }

    // #12419: a quoted body's apostrophe no longer opens a quote for the
    // lifter or a later pipe stage's tokenizer; the writes beside it remain.
    #[test]
    fn write_targets_read_past_a_quoted_heredoc_body_12419() {
        for (command, want) in [
            (
                "B=$(cat <<'EOF'\nit's (a note\nEOF\n) && echo x > out.txt",
                vec!["out.txt"],
            ),
            ("cat <<'EOF' | tee out.txt\nit's\nEOF", vec!["out.txt"]),
            (
                "cat <<'EOF' | sed -i '' s/a/b/ src/lib.rs\nit's\nEOF",
                vec!["src/lib.rs"],
            ),
            (
                "sed -i '' -E \\\n -e 's#a#b#' src/lib.rs",
                vec!["src/lib.rs"],
            ),
            ("cat <<'EOF' | sed -n 1,4p\nit's\nEOF", vec![]),
        ] {
            assert_eq!(targets(command), want, "{command}");
        }
        // An unclosed `$(` is still refused once its body is blanked.
        assert!(shell_write_targets("echo $(cat <<'EOF'\nit's\nEOF\n", &|_| false).is_err());
    }

    // #9699 (c): an open quote sends `lift` to its quote-blind pass, which
    // once scanned to the end of input for every unclosed `(` — quadratic.
    // At the egress cap's size it now finishes far inside the bound.
    #[test]
    fn lift_bodies_is_linear_on_an_open_quote_and_many_parens_9699() {
        let command = format!("echo 'x {}", "(".repeat(65_000));
        let (send, recv) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let heredocs = HeredocBodies::scan(&command);
            let lifted =
                lift_bodies(&command, &heredocs).map(|(outer, bodies)| (outer.len(), bodies.len()));
            let _ = send.send(lifted);
        });
        let lifted = recv
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("65 000 unclosed `(` behind an open quote must lift within 2 s");
        assert_eq!(lifted, Ok((65_008, 0)));
    }

    // #9699 (c): `ParenCloses` answers as `close_of` does, for every `(` an
    // opener can end on, over every command of up to 7 bytes from the bytes
    // that move a paren scan.
    #[test]
    fn paren_closes_answer_as_close_of_9699() {
        const ALPHABET: &[u8] = b"()\\`a";
        for len in 0..=7u32 {
            for code in 0..ALPHABET.len().pow(len) {
                let (mut bytes, mut rest) = (Vec::new(), code);
                for _ in 0..len {
                    bytes.push(ALPHABET[rest % ALPHABET.len()]);
                    rest /= ALPHABET.len();
                }
                let parens = ParenCloses::scan(&bytes);
                for start in (1..=bytes.len()).filter(|&s| bytes[s - 1] == b'(') {
                    assert_eq!(
                        parens.close(start),
                        close_of(&bytes, start, false, false),
                        "{:?} from {start}",
                        String::from_utf8_lossy(&bytes)
                    );
                }
            }
        }
    }

    // #12431 F1: a shell-run unquoted body is lifted whole AND has its `$( )`
    // judged by the expanded route; with no shared dedupe each layer judged
    // the next twice, about 2.4^n walks. Each text must be judged once, and
    // the innermost write still read.
    #[test]
    fn write_targets_judge_each_heredoc_substitution_once_12431() {
        use super::super::heredoc::scan_work::take;
        let n: u64 = 12;
        let command = (0..n)
            .rev()
            .fold("echo x > src/lib.rs".to_string(), |inner, k| {
                format!("bash <<E{k}\n$({inner}\n)\nE{k}")
            });
        take(Site::JudgedBody);
        let found = targets(&command);
        let judged = take(Site::JudgedBody);
        assert!(found.contains(&"src/lib.rs".to_string()), "{found:?}");
        println!("n={n} nest judged {judged} texts");
        assert!(judged <= 8 * n, "n={n} nest judged {judged} texts");
    }

    /// #13057: a `\`-escaped one-byte `;`, `&` or `|` stays in its word; an
    /// even `\` run, a two-byte operator and a quoted `\` still cut.
    #[test]
    fn an_escaped_separator_is_one_word_13057() {
        for whole in [
            "sed -n 95,125p\\;225,330p f.ts",
            "echo a \\& b \\| c",
            "find . -exec cp a b \\;",
        ] {
            assert_eq!(segments_past_escapes(whole), [whole], "{whole:?}");
        }
        for (command, cut) in [
            ("echo a\\\\; b", vec!["echo a\\\\", " b"]),
            ("echo 'a\\'; b", vec!["echo 'a\\'", " b"]),
            ("echo x\\&& cp a b", vec!["echo x\\", " cp a b"]),
        ] {
            assert_eq!(segments_past_escapes(command), cut, "{command:?}");
        }
    }

    /// #13057: a shell or parameter word in an EARLIER command on the
    /// operator line cannot read the body; the owner, a later pipe stage, and
    /// a group, loop or function around the owner can.
    #[test]
    fn an_earlier_command_on_the_operator_line_runs_no_body_13057() {
        let runs = |line: &str| owner_runs_a_shell(line, line.find("<<").expect("op"));
        for line in [
            "bash x.sh \"a (b)\"; cat > f <<'E'",
            "$D a 2>&1 | tail -1; T=$(date); cat >> f <<E",
            "bash x.sh | cat <<'E'",
            "bash x.sh && cat 2>&1 <<'E'",
            "S=\"/tmp/$USER\"; cat > \"$S/a.py\" <<'E'",
        ] {
            assert!(!runs(line), "{line:?}");
        }
        for line in [
            "cat <<'E' | bash",
            "{ bash; } <<'E'",
            "x; { bash; } <<'E'",
            "while read l; do bash; done <<'E'",
            "f() { bash; }; f <<'E'",
            "function f { bash; }; f <<'E'",
            "( x; bash ) <<'E'",
            "D=bash; $D <<'E'",
            "echo \"a; b\" && bash <<'E'",
            "x=$(bash; cat <<'E'",
            "bash -c \"x; cat\" <<'E'",
            // #13057 (critic): a cut byte inside `"$( … )"` or a backtick
            // in `"…"` is no top-level separator.
            "bash -s \"$(echo \"a;b\")\" <<'E'",
            "bash -s \"$(echo \"a&b\")\" <<'E'",
            "bash -s \"$(echo \"a|b\")\" <<'E'",
            "bash -s \"`echo \"a;b\"`\" <<'E'",
        ] {
            assert!(runs(line), "{line:?}");
        }
        assert_eq!(owner_part("a; b | cat <<E", 11), " cat <<E");
        assert_eq!(owner_part("a 2>&1 <<E", 7), "a 2>&1 <<E");
    }
}
