//! Narrow grants and refusal hints beside the #7266 secret-read rule (#8093,
//! #8110, #8520, #8660).
//!
//! Why: `pm_guard_secret_read` sits at its SLOC cap. Each grant here is one
//! command shape that names a secret-bearing file and prints none of its
//! bytes; each hint names the supported route for a shape the rule keeps
//! refusing, so an agent is not left guessing.
//! What: [`same_class_copy`] (#8093) and [`is_tokeninfo_url`] (#8110)
//! are grants the read rule asks before it denies; [`refusal_hint`] (#8520,
//! #8660) is appended to its refusal. A grant answers `false` for anything it
//! cannot read, so the read rule's deny stands.
//! Test: `pm_guard_secret_handling_tests.rs`.

use std::borrow::Cow;
use std::path::Path;

use crate::commands::hook_rewrite::strip_wrapper_prefix;
use crate::commands::pm_guard_bash::substitutions::mktemp_value;
use crate::commands::pm_guard_bash::{lone_inert_heredoc, tokenize};
use crate::commands::pm_guard_secret_read::{
    NESTED_COMMAND_MARKERS, Scan, command_basename, is_secret_read_target, secret_files_named_in,
};

/// Short `cp` flags a same-class copy may carry. None of them prints a file's
/// bytes or changes which file is written.
const SAME_CLASS_COPY_FLAGS: &[char] = &['p', 'n', 'i', 'f', 'v'];

/// Bytes that make the shell rewrite a word before `cp` sees it.
const SHELL_REWRITE_BYTES: &[char] = &['$', '`', '*', '?', '[', ']', '{', '}', '~'];

/// Whether `segment` copies one secret-bearing file to a sibling name the read
/// rule also refuses (#8093).
///
/// Why: the read rule refuses every verb outside its safe list, so a dated
/// backup of a Terraform state beside itself had no permitted spelling. A copy
/// prints nothing, and a destination the read rule refuses cannot be read back,
/// so the copy launders nothing. The copy stays in the source's own directory,
/// so it cannot carry a key from `~/.ssh` into a repository that a docs-only
/// commit and a push would then publish.
/// What: `true` only for a whole command that is `cp [-pnifv…] [--] <src>
/// <dst>` with no wrapper, no other segment and no nested command, the
/// program word exactly `cp` (a path such as `./cp` gets no grant), both
/// operands literal and in the same directory (compared lexically), both
/// [`is_secret_read_target`], and every word in `named` cut from one of them.
/// A long flag, a third operand, a redirect, an expansion or another
/// directory keeps the deny. The #7122 worktree-destination rule judges the
/// same command on its own. Both operands are resolved against `cwd`, the
/// hook's working directory, unless absolute; one that cannot be resolved
/// keeps the deny. The source must be a regular file with one link, and the
/// destination nothing or such a file, since `cp` follows a symlink, writes
/// into a directory, and shares bytes through a hard link.
/// Residual: tests prove the refusal for a directory, a symlink and a hard
/// link. Nothing made between the hook and the copy is seen. Making a symlink,
/// FIFO or hard link under a secret-class name needs a command this rule
/// refuses, or the #8879 interpreter residual.
/// Test: `allows_a_same_class_copy_8093`, `denies_a_copy_out_of_the_class_8093`,
/// `denies_a_same_class_copy_onto_a_directory_or_symlink_8093`,
/// `denies_a_compound_or_wrapped_same_class_copy_8093`,
/// `denies_a_same_class_copy_through_a_hard_link_8093`,
/// `denies_a_same_class_copy_from_a_symlink_or_missing_source_8093`.
pub(crate) fn same_class_copy(segment: &str, named: &[String], cwd: Option<&Path>) -> bool {
    if NESTED_COMMAND_MARKERS.iter().any(|m| segment.contains(m)) {
        return false;
    }
    let Ok(argv) = tokenize(segment) else {
        return false;
    };
    // #8093: a wrapper (`command`, `env -C`, `sudo`) may run another `cp` or
    // move the working directory, so only a bare `cp` is read.
    // #8093: the lexer has removed every backslash, so the word must be `cp`
    // itself; `./cp` or `bin/cp` can be `cat` under that name.
    if strip_wrapper_prefix(&argv) != Some(0) || argv.first().map(String::as_str) != Some("cp") {
        return false;
    }
    let mut operands: Vec<&str> = Vec::new();
    let mut options_ended = false;
    for token in &argv[1..] {
        if !options_ended && token == "--" {
            options_ended = true;
        } else if !options_ended && token.starts_with('-') {
            let cluster = &token[1..];
            if cluster.is_empty() || !cluster.chars().all(|c| SAME_CLASS_COPY_FLAGS.contains(&c)) {
                return false;
            }
        } else {
            operands.push(token);
        }
    }
    let [source, dest] = operands.as_slice() else {
        return false;
    };
    let literal = |op: &str| !op.is_empty() && !op.contains(SHELL_REWRITE_BYTES);
    if !(literal(source) && literal(dest)) || directory_of(source) != directory_of(dest) {
        return false;
    }
    if !(is_secret_read_target(source) && is_secret_read_target(dest)) {
        return false;
    }
    let cut: Vec<String> = [*source, *dest]
        .iter()
        .flat_map(|op| secret_files_named_in(op, Scan::Argv))
        .collect();
    if !named.iter().all(|word| cut.contains(word)) {
        return false;
    }
    // #8093: an operand that cannot be resolved cannot be inspected.
    let resolve = |op: &str| {
        let op = Path::new(op);
        match cwd {
            _ if op.is_absolute() => Some(op.to_path_buf()),
            Some(cwd) => Some(cwd.join(op)),
            None => None,
        }
    };
    let (Some(source), Some(dest)) = (resolve(source), resolve(dest)) else {
        return false;
    };
    // #13887: disk reads, off the text clock.
    crate::commands::pm_guard_text_clock::outside(|| {
        match std::fs::symlink_metadata(&dest) {
            Ok(meta) if !is_lone_file(&meta) => return false,
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return false,
            _ => {}
        }
        std::fs::symlink_metadata(&source).is_ok_and(|meta| is_lone_file(&meta))
    })
}

/// Whether `meta` is a regular file with one link (#8093). A symlink, a
/// directory, a FIFO or a hard-linked file answers `false`.
fn is_lone_file(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.file_type().is_file() && meta.nlink() == 1
    }
    // No link count to read: fail closed.
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

/// The directory part of an operand as written, `.` when it has none.
fn directory_of(operand: &str) -> &Path {
    Path::new(operand)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Whether the whole of `command` is `cat` writing one quoted here-document
/// body to a literal file (#7833).
///
/// Why: the #7266 body scan read `print(r.key)` and `rows.append({"id"…` in a
/// script an agent was writing as secret file names. `cat` with a quoted
/// delimiter writes the body verbatim and prints nothing, so no byte of any
/// file reaches the transcript. Writing it grants nothing new: the Write tool
/// already puts the same bytes at the same path, because
/// `evaluate_secret_file_read_tool` judges a Write's `file_path` and never its
/// `content`.
/// What: [`lone_inert_heredoc`] accepts the command, so its delimiter is a
/// quoted word the #9150 allowlist reads as the shell does, its operator line
/// is first and carries no `|`, `;`,
/// `&` or `$`, and nothing follows the terminator. The operator line must
/// also be `cat` with a `>`/`>>` redirect to a file that is not a device
/// ([`writes_to_a_device`]): a body `cat` prints, an interpreter runs, or an
/// unquoted delimiter expands keeps the scan. The operator line's own argv
/// keeps its scan, so `cat > .env <<'EOF'` denies. The #7266 read rule skips
/// its body scan and the copy rule blanks the body.
/// Residual, shared with the Write tool: a file a tool runs with no command
/// naming it (`.git/hooks/*`, an rc file such as `~/.zshenv` given as an
/// absolute path, `conftest.py` under pytest, `build.rs` under cargo) runs the
/// body unjudged. A relative destination inside `/dev`, or a destination
/// pre-placed as a symlink to `/dev/stdout`, is not seen: this function has no
/// cwd to resolve the destination from, and its caller in
/// `pm_guard_secret_read` sits at its line cap (#7833).
/// Test: `guard_7833_a_quoted_body_cat_writes_to_a_file_is_data`.
pub(crate) fn body_written_to_a_file(command: &str) -> bool {
    if lone_inert_heredoc(command).is_none() {
        return false;
    }
    let line = command.trim_start().lines().next().unwrap_or_default();
    // `lone_inert_heredoc` passed `cat` only with a redirect beside `<<WORD`.
    let Some(argv) = shlex::split(line) else {
        return false;
    };
    if argv.len() <= 2 || argv[0] != "cat" {
        return false;
    }
    let redirect: Vec<&str> = argv[1..]
        .iter()
        .map(String::as_str)
        .filter(|t| !t.starts_with("<<"))
        .collect();
    let dest = match redirect.as_slice() {
        [">" | ">>", path] => Some(*path),
        [glued] => glued.strip_prefix(">>").or_else(|| glued.strip_prefix('>')),
        _ => None,
    };
    // #8093: `/dev/stdout` and its kin print the body to the transcript.
    dest.is_some_and(|dest| !writes_to_a_device(dest))
}

/// Placeholder a destination's `$NAME` reference becomes for the shape check.
const VARIABLE_PLACEHOLDER: &str = "TM_PM_GUARD_VAR";

/// [`body_written_to_a_file`], also accepting a destination that names a
/// shell variable (`cat > "$S/x.py" <<'EOF'`), for the copy rule only (#12361).
///
/// Why: #12361 — a script body such as `json.dump([{k:r[k] …` written to
/// `"$S/x.py"` was refused as reproducing a secret-shaped file, because
/// [`lone_inert_heredoc`] rejects any `$` on the operator line and the copy
/// rule then read the body as argv. A quoted body that `cat` writes to a file
/// copies no file, whatever the destination expands to.
/// What: rewrites each `$NAME` or `${NAME}` on the operator line to a
/// placeholder and asks [`body_written_to_a_file`] about the result. Every
/// other `$` form (`$(`, `${X:-y}`, `$1`, a lone `$`) answers `false`, as does
/// a `$` in any word but the redirect destination. A `false` keeps today's
/// scan, so nothing fails open. The read rule still calls
/// [`body_written_to_a_file`] and keeps its body scan here: the variable may
/// name `/dev/stdout`, which prints the body. Leading plain assignments
/// (`S=/tmp/x` then a newline, `;` or `&&`) are skipped first
/// ([`after_plain_assignments`]); once any is skipped, the destination must
/// resolve through those values to a path under a system temp root
/// ([`lands_in_system_temp`]). The trust-anchor rule reads only some assigned
/// destinations (a bare `"$S"` as a name in the working directory), so the
/// grant must not lean on it. C1 class (#12361): a value may also be one
/// `mktemp` substitution ([`mktemp_value`]), an assignment may sit behind
/// `declare`/`typeset`, and a `<<\WORD` delimiter reads as `<<'WORD'`.
/// Test: `guard_12361_a_quoted_body_cat_to_a_variable_path_is_data`,
/// `guard_12361_an_assigned_variable_dest_quoted_body_is_data`,
/// `guard_12361_an_assigned_variable_cannot_reach_an_anchor_or_secret`,
/// `guard_12361_a_quoted_body_never_changes_the_verdict_class`,
/// `guard_12361_an_unparsed_heredoc_or_unresolved_dest_keeps_the_scan`.
pub(crate) fn body_written_to_a_file_or_variable_path(command: &str) -> bool {
    // #12361: `S=/tmp/x` before the heredoc copies nothing either.
    let (command, assigned) = after_plain_assignments(command);
    // #12361: `<<\EOF` quotes the body as `<<'EOF'` does.
    let quoted = backslash_delimiter_quoted(command);
    let command: &str = &quoted;
    if body_written_to_a_file(command) {
        return true;
    }
    let trimmed = command.trim_start();
    let line = trimmed.lines().next().unwrap_or_default();
    if !line.contains('$') {
        return false;
    }
    // #12361: only the destination word may carry a variable.
    let Some(argv) = shlex::split(line) else {
        return false;
    };
    let dest_index = argv.iter().position(|t| t.contains('$'));
    let Some(dest_index) = dest_index else {
        return false;
    };
    let after_redirect = dest_index > 0 && matches!(argv[dest_index - 1].as_str(), ">" | ">>");
    let glued = argv[dest_index].starts_with('>');
    let dollars = argv.iter().filter(|t| t.contains('$')).count();
    if dollars != 1 || !(after_redirect || glued) {
        return false;
    }
    // #12361: an assigned destination must resolve under a temp root.
    let dest = argv[dest_index].trim_start_matches('>');
    if !assigned.is_empty() && !lands_in_system_temp(dest, &assigned) {
        return false;
    }
    let Some(rewritten) = replace_plain_variables(line) else {
        return false;
    };
    body_written_to_a_file(&format!("{rewritten}{}", &trimmed[line.len()..]))
}

/// `command` past its leading plain assignment statements, with the
/// `(name, value)` pairs skipped; `command` itself and no pairs when it opens
/// with anything else (#12361).
///
/// What: drops statements such as `S=/tmp/x/`, `export S=/tmp/x A=b` or
/// `S=$(mktemp -d)`, each ended by a newline, `;` or `&&`, while every word is
/// `NAME=value` ([`plain_assignments`]). Any other word, a background `&`, or
/// a `;`/`&` inside a substitution stops the skip, so the caller judges the
/// rest as before. A name assigned twice skips nothing: the trust-anchor rule
/// reads only the first value. A `mktemp` value beside a `TMPDIR` or `PATH`
/// assignment skips nothing: either one moves or replaces the `mktemp` call.
fn after_plain_assignments(command: &str) -> (&str, Vec<(&str, String)>) {
    let start = command.trim_start();
    let mut rest = start;
    let mut assigned: Vec<(&str, String)> = Vec::new();
    let mut from_mktemp = false;
    while let Some(at) = rest.find(['\n', ';', '&']) {
        let sep = match &rest[at..] {
            s if s.starts_with("&&") => 2,
            s if s.starts_with('&') => break,
            _ => 1,
        };
        let Some(found) = plain_assignments(&rest[..at]) else {
            break;
        };
        for (name, value, mktemp) in found {
            if assigned.iter().any(|(n, _)| *n == name) {
                return (start, Vec::new());
            }
            from_mktemp |= mktemp;
            assigned.push((name, value));
        }
        rest = rest[at + sep..].trim_start();
    }
    // #12361: `TMPDIR` moves a default `mktemp`; `PATH` may run another one.
    if from_mktemp
        && assigned
            .iter()
            .any(|(n, _)| matches!(*n, "TMPDIR" | "PATH"))
    {
        return (start, Vec::new());
    }
    (rest, assigned)
}

/// The `(name, value, from_mktemp)` triples `statement` assigns when it is one
/// or more `NAME=value` words, optionally behind `export`, `declare` or
/// `typeset` with no option; `None` otherwise (#12361).
///
/// What: a value is literal path bytes, the same bytes inside one `"…"` or
/// `'…'` span (resolved as the unquoted value), or one `mktemp`
/// substitution, whose value is the path it creates ([`mktemp_value`]). Any
/// other single-quoted value answers `None`. Words split as
/// [`assignment_words`] splits them.
fn plain_assignments(statement: &str) -> Option<Vec<(&str, String, bool)>> {
    // #12361 critic: bash splits words on blanks only; U+00A0, `\v` or `\f`
    // joins what `split_whitespace` would cut into two assignments.
    if statement
        .chars()
        .any(|c| c.is_whitespace() && c != ' ' && c != '\t')
    {
        return None;
    }
    let mut words = assignment_words(statement)?.into_iter().peekable();
    // #12361: at top level `declare`/`typeset` with no option assigns a global.
    if words
        .peek()
        .is_some_and(|w| matches!(*w, "export" | "declare" | "typeset"))
    {
        words.next();
    }
    let mut triples = Vec::new();
    for word in words {
        let (name, value) = word.split_once('=')?;
        if !is_shell_name(name) {
            return None;
        }
        // #12361: quoted literal value resolves as the unquoted value.
        let unquoted = quoted_inner(value).unwrap_or(value);
        let literal = unquoted
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-:+@,%".contains(c));
        if literal {
            triples.push((name, unquoted.to_owned(), false));
        } else if value.contains('\'') {
            // A single quote outside the literal form keeps the no-grant path.
            return None;
        } else {
            triples.push((name, mktemp_value(value)?, true));
        }
    }
    (!triples.is_empty()).then_some(triples)
}

/// The bytes inside `value` when it is one `"…"` or `'…'` span holding no
/// other quote; `None` otherwise (#12361).
fn quoted_inner(value: &str) -> Option<&str> {
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let inner = value.strip_prefix(quote)?.strip_suffix(quote)?;
    (!inner.contains(['"', '\''])).then_some(inner)
}

/// `statement` split into words at blanks, the way bash splits an assignment
/// statement, or `None` when the guard cannot split it as bash would (#12361).
///
/// Why: [`plain_assignments`] grants on the values these words carry, so a
/// blank inside a quote or a substitution must not cut one word into two
/// assignments (`S="/tmp/x .env"`), and a form the splitter does not model
/// must stop the grant rather than guess.
/// What: splits at a space or tab outside `$(…)`, backticks, double quotes
/// and single quotes. A single quote opens a span only at the top level; a
/// single quote inside double quotes, a substitution or backticks answers
/// `None`, as do a backslash anywhere and a span left open.
/// Test: `guard_12361_an_assigned_variable_dest_quoted_body_is_data`,
/// `guard_12361_parser_no_grant_arms_are_refused`,
/// `guard_12361_json_body_verdict_equals_plain_body_verdict`.
fn assignment_words(statement: &str) -> Option<Vec<&str>> {
    let (mut words, mut start) = (Vec::new(), 0);
    let (mut depth, mut tick, mut dquote, mut squote) = (0usize, false, false, false);
    let mut chars = statement.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if squote {
            squote = c != '\'';
            continue;
        }
        match c {
            '\'' if depth == 0 && !tick && !dquote => squote = true,
            '\'' | '\\' => return None,
            '"' => dquote = !dquote,
            '`' => tick = !tick,
            '$' if chars.peek().is_some_and(|(_, n)| *n == '(') => {
                chars.next();
                depth += 1;
            }
            '(' if depth > 0 => depth += 1,
            ')' if depth > 0 => depth -= 1,
            ' ' | '\t' if depth == 0 && !tick && !dquote => {
                if at > start {
                    words.push(&statement[start..at]);
                }
                start = at + 1;
            }
            _ => {}
        }
    }
    if depth > 0 || tick || dquote || squote {
        return None;
    }
    if statement.len() > start {
        words.push(&statement[start..]);
    }
    Some(words)
}

/// `command` with a `<<\WORD` or `<<-\WORD` delimiter on its first line
/// spelled `<<'WORD'` or `<<-'WORD'`, or `command` unchanged (#12361).
///
/// Why: bash quotes the body for `<<\EOF` exactly as for `<<'EOF'`, but the
/// #9150 delimiter allowlist behind [`lone_inert_heredoc`] reads only the
/// quoted-word spellings, so a `<<\EOF` body was scanned as argv.
/// What: rewrites the first `<<` (after an optional `-`) followed by `\` and a
/// word of `[A-Za-z0-9_.-]` that ends the line or is followed by a blank. A
/// word with trailing text (`<<\EOF;`, `<<\EOF'x'`), a backslash inside the
/// word (`<<E\OF`) or an empty word is returned unchanged, so the caller's
/// checks see the original text and grant nothing new. The rewrite feeds the
/// grant check only; every other rule judges the original command.
/// Test: `guard_12361_a_quoted_body_never_changes_the_verdict_class`,
/// `guard_12361_parser_no_grant_arms_are_refused`.
fn backslash_delimiter_quoted(command: &str) -> Cow<'_, str> {
    let line = command.lines().next().unwrap_or_default();
    let Some(op) = line.find("<<") else {
        return Cow::Borrowed(command);
    };
    let dash = usize::from(line[op + 2..].starts_with('-'));
    let after = &line[op + 2 + dash..];
    let Some(tail) = after.strip_prefix('\\') else {
        return Cow::Borrowed(command);
    };
    let len = tail
        .find(|c: char| !(c.is_ascii_alphanumeric() || "_.-".contains(c)))
        .unwrap_or(tail.len());
    if len == 0
        || !tail[len..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t')
    {
        return Cow::Borrowed(command);
    }
    let word_at = op + 2 + dash;
    Cow::Owned(format!(
        "{}'{}'{}",
        &command[..word_at],
        &tail[..len],
        &command[word_at + 1 + len..]
    ))
}

/// Whether `s` is a shell variable name: `[A-Za-z_][A-Za-z0-9_]*`.
fn is_shell_name(s: &str) -> bool {
    s.chars()
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        && s.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// `line` with each `$NAME` and `${NAME}` replaced by
/// [`VARIABLE_PLACEHOLDER`]; `None` when any `$` is another form (#12361).
fn replace_plain_variables(line: &str) -> Option<String> {
    substitute_variables(line, |_| Some(VARIABLE_PLACEHOLDER))
}

/// Whether `dest`, with every variable replaced by the value the command
/// assigned it, is an absolute path with no `..` under a system temp root
/// whose name the read rule does not refuse (#12361). An unassigned
/// variable, another `$` form or a second `$` answers `false`.
fn lands_in_system_temp(dest: &str, assigned: &[(&str, String)]) -> bool {
    // #12361 critic: `"$S$T"` may join fragments into a secret-shaped name.
    if dest.matches('$').count() != 1 {
        return false;
    }
    let value = |name: &str| {
        assigned
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    };
    let Some(resolved) = substitute_variables(dest, value) else {
        return false;
    };
    let path = Path::new(&resolved);
    // `"${S}v"` with `S=/tmp/x/.en` is `.env` only once resolved.
    !is_secret_read_target(&resolved)
        && path.is_absolute()
        && !path
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        && trusty_common::bin_resolve::is_under_system_temp(path)
}

/// `line` with each `$NAME` and `${NAME}` replaced by `value(NAME)`; `None`
/// when any `$` is another form or `value` has no answer (#12361).
fn substitute_variables<'v>(line: &str, value: impl Fn(&str) -> Option<&'v str>) -> Option<String> {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let (name, consumed) = match after.strip_prefix('{') {
            Some(braced) => {
                let close = braced.find('}')?;
                (&braced[..close], close + 2)
            }
            None => {
                let end = after
                    .find(|c: char| c != '_' && !c.is_ascii_alphanumeric())
                    .unwrap_or(after.len());
                (&after[..end], end)
            }
        };
        if !is_shell_name(name) {
            return None;
        }
        out.push_str(value(name)?);
        rest = &after[consumed..];
    }
    out.push_str(rest);
    Some(out)
}

/// Whether `dest` may name a file under `/dev` or `/proc` (#8093).
///
/// What: folds `.` and `..` lexically. An absolute path, or a relative one
/// whose `..` climbs past its start and so may reach `/`, answers `true` when
/// its first remaining component is `dev` or `proc`.
fn writes_to_a_device(dest: &str) -> bool {
    use std::path::Component;
    let mut parts = Vec::new();
    let mut rooted = false;
    for component in Path::new(dest).components() {
        match component {
            Component::RootDir => rooted = true,
            // An unmatched `..` may climb to `/` from an unknown cwd.
            Component::ParentDir => rooted |= parts.pop().is_none(),
            Component::Normal(part) => parts.push(part),
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    rooted && matches!(parts.first().and_then(|p| p.to_str()), Some("dev" | "proc"))
}

/// Programs whose URL operand the #8110 grant reads (#8110).
pub(crate) const URL_FETCHERS: &[&str] = &["curl", "wget"];

/// Google's OAuth2 token-introspection endpoints, as `host/path` (#8110).
///
/// Why: each answers with a token's scopes, audience and expiry, never with a
/// credential. The list is explicit because a URL in general can print one —
/// a cloud metadata server's `…/service-accounts/default/token` returns an
/// access token — so a URL is not exempt for being remote.
const TOKENINFO_ENDPOINTS: &[&str] = &[
    "oauth2.googleapis.com/tokeninfo",
    "www.googleapis.com/oauth2/v1/tokeninfo",
    "www.googleapis.com/oauth2/v2/tokeninfo",
    "www.googleapis.com/oauth2/v3/tokeninfo",
];

/// Whether `token` is an `https://` URL of one of [`TOKENINFO_ENDPOINTS`]
/// (#8110).
///
/// Why: the word cut reads `https://oauth2.googleapis.com/tokeninfo` as the
/// path `//oauth2.googleapis.com/tokeninfo`, whose basename is in the `token*`
/// family, so a curl to Google's introspection endpoint was refused as a file
/// read.
/// What: case-insensitive `https://` plus a listed `host/path`, then nothing
/// or a `?` query. The query may carry no shell syntax except a plain `$NAME`
/// variable, so a substitution keeps the scan. The caller checks the program
/// is a [`URL_FETCHERS`] entry.
/// Test: `allows_a_url_operand_of_a_fetcher_8110`,
/// `denies_a_local_file_beside_or_inside_a_url_8110`.
pub(crate) fn is_tokeninfo_url(token: &str) -> bool {
    let lower = token.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("https://") else {
        return false;
    };
    let (endpoint, query) = rest.split_once('?').unwrap_or((rest, ""));
    if !TOKENINFO_ENDPOINTS.contains(&endpoint) {
        return false;
    }
    if query.contains(|c: char| c.is_whitespace() || "`'\"\\(){}<>|;&#/".contains(c)) {
        return false;
    }
    // Only `$NAME`: `$(`, `${` and `$'…'` were refused above.
    query
        .match_indices('$')
        .all(|(at, _)| query[at + 1..].starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'))
}

/// The sentence a refusal of `word` in `segment` ends with, or `""`.
///
/// Why: two refused shapes kept sending agents to workarounds because the
/// refusal named no supported route. A Terraform root whose state lives in a
/// main checkout had no named applier (#8660), and a count-only `grep -c` of a
/// dotenv file, local or over `aws ssm`, read as a harmless integer (#8520).
/// What: a Terraform state or vars name gets the apply route; a `grep` count
/// or presence flag gets the reason a count is refused and what to run
/// instead. Neither changes the verdict.
/// Test: `a_terraform_refusal_names_who_applies_8660`,
/// `a_count_refusal_names_the_supported_route_8520`.
pub(crate) fn refusal_hint(word: &str, segment: &str) -> &'static str {
    let base = command_basename(word).to_ascii_lowercase();
    if base.contains(".tfvars") || base.contains(".tfstate") {
        return TERRAFORM_HINT;
    }
    if counts_matches(segment) {
        return COUNT_HINT;
    }
    ""
}

/// #8660: who applies a Terraform root whose state lives in a main checkout.
const TERRAFORM_HINT: &str = " A Terraform root whose state and `terraform.tfvars` live in a main \
     checkout is applied from that checkout, by the operator or by `local-ops` dispatched there: \
     `terraform apply` in the root reads `./terraform.tfvars` itself, so no command names it. A \
     worktree agent may run `terraform plan|apply -state=<that state file>` and names no vars \
     file (issue #8660).";

/// #8520: why a count is refused, and the route that replaces it.
const COUNT_HINT: &str = " A count or presence read (`grep -c`, `grep -q`, `grep -l`) is \
     refused too, on this host or sent to another through `ssh` or `aws ssm`: the pattern is \
     yours to choose, so repeated counts spell the value out. To learn whether a key is set, run \
     the consuming service's own config check or health endpoint, or ask the operator to run the \
     count (issue #8520).";

/// Whether `segment` runs a grep-family program with a count or presence flag,
/// read loosely enough to see one inside an `ssh`/`aws ssm` command string.
fn counts_matches(segment: &str) -> bool {
    let words: Vec<&str> = segment
        .split(|c: char| c.is_whitespace() || "'\"[],=;".contains(c))
        .filter(|w| !w.is_empty())
        .collect();
    let greps = words.iter().any(|w| {
        matches!(
            command_basename(w).as_str(),
            "grep" | "egrep" | "fgrep" | "rg"
        )
    });
    let counts = words.iter().any(|w| {
        matches!(
            *w,
            "--count" | "--quiet" | "--silent" | "--files-with-matches" | "--files-without-match"
        ) || (w.len() > 1
            && w.starts_with('-')
            && !w.starts_with("--")
            && w[1..].chars().all(|c| c.is_ascii_alphabetic())
            && w[1..].contains(['c', 'q', 'l', 'L']))
    });
    greps && counts
}

#[cfg(test)]
#[path = "pm_guard_secret_handling_tests.rs"]
mod tests;
