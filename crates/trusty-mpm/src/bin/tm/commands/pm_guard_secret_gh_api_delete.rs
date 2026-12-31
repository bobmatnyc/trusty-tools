//! `tm hook --pm-guard` — a `gh api` DELETE of a GitHub secret (#8875, the
//! #8869 design's `gh api -X DELETE` DENY row), and the other calls that
//! delete one: `gh secret delete`, a `gh alias` that runs a DELETE, and a
//! `curl` DELETE of a `secrets` path.
//!
//! Why: the read rule judges a path by its basename, and in
//! `repos/O/R/actions/secrets/NAME` that is the secret's name, which is not a
//! secret-shaped word, so the rule never looked. The call deletes a repo's,
//! org's or environment's Actions, Dependabot or Codespaces secret — damage,
//! not a leak — so it is judged by method and endpoint, not by the file class.
//! What: [`evaluate_gh_api_secret_delete`]. A child of
//! `pm_guard_secret_consumers` (split out for the 500-SLOC cap), so it shares
//! that module's redirect reading.
//! Test: `denies_a_gh_api_delete_of_any_secret_8875`,
//! `keeps_the_get_listing_and_literal_non_secret_deletes_8875`,
//! `denies_a_delete_whose_endpoint_the_guard_cannot_read_8875`,
//! `denies_the_round_three_forms_8875`,
//! `every_gh_api_delete_arm_fails_closed_8875`; end to end,
//! `pm_guard_denies_a_gh_api_delete_of_a_secret_8875`.

use super::is_redirect_shaped;
use crate::commands::pm_guard_bash::{
    lone_inert_heredoc, segment_substitution_spans, split_heredoc_bodies, split_shell_segments,
    tokenize,
};
use crate::commands::pm_guard_python_text::starts_no_program;
use crate::commands::pm_guard_secret_read::command_basename;
use crate::commands::pm_guard_work_budget::spend;
use plain::{flags_only, one_plain_command};
use rebound::{Rebinds, rebound_call_deletes};

// #10566: the names a command rebinds, split out for the 500-SLOC cap.
#[path = "pm_guard_secret_rebound.rs"]
mod rebound;

// #10548: the plain-command reading, split out for the 500-SLOC cap.
#[path = "pm_guard_secret_plain_command.rs"]
mod plain;

/// `gh api` switches: they take no value (pflag also accepts `--name=bool`).
const GH_API_SWITCHES: &[&str] = &[
    "--include",
    "--paginate",
    "--silent",
    "--slurp",
    "--verbose",
    "--help",
];

/// `gh api` long options that take one value.
const GH_API_VALUED: &[&str] = &[
    "--method",
    "--header",
    "--raw-field",
    "--field",
    "--input",
    "--jq",
    "--template",
    "--cache",
    "--preview",
    "--hostname",
];

/// `curl` short options that take a value (the value is the rest of the word
/// or the next word), besides `-X`.
const CURL_VALUED_SHORT: &[char] = &[
    'A', 'b', 'c', 'C', 'd', 'D', 'e', 'E', 'F', 'H', 'K', 'm', 'o', 'P', 'Q', 'r', 't', 'T', 'u',
    'U', 'w', 'x', 'y', 'Y', 'z',
];

/// `curl` long options that take a value, besides `--request` and `--url`.
const CURL_VALUED_LONG: &[&str] = &[
    "header",
    "data",
    "data-raw",
    "data-binary",
    "data-urlencode",
    "data-ascii",
    "json",
    "user",
    "output",
    "user-agent",
    "referer",
    "cookie",
    "cookie-jar",
    "form",
    "write-out",
    "proxy",
    "oauth2-bearer",
    "max-time",
    "connect-timeout",
    "config",
    "cert",
    "key",
    "cacert",
    "retry",
    "upload-file",
    "dump-header",
];

/// Programs whose operands are a command text of their own (`ssh host 'cmd'`,
/// `eval 'cmd'`), as the sibling credential rule reads them.
const OPERAND_RUNNERS: &[&str] = &["ssh", "eval"];

/// Re-judge nesting (`ssh`/`eval` operands, `$S -c`, a shell alias) the rule
/// follows before refusing — the `credential_print` cap.
const MAX_DEPTH: usize = 8;

/// Refuse a call that DELETEs a GitHub secret: `Some(reason)` denies.
///
/// Why: see the module doc. A pre-filter on the word `secrets` failed open
/// (#8875 round 2): `$'…sec\x72ets…'`, `sec{r..r}ets`, an endpoint piped in by
/// `xargs`, or an `$EP` bound in an earlier call name no `secrets` word, yet
/// the shell hands gh a secrets path. Round 3 (owner ruling): an unlexable
/// call is refused outright, with no word heuristic to slip past.
/// What: each segment that runs `gh api` — the program `gh` by basename or a
/// word the shell rewrites (`$G`, `g[h]`), then `api` or a rewritten word
/// (`$A`, `{api,}`) — is read the way gh's pflag parser reads it (`-X DELETE`,
/// `-XDELETE`, `-X=DELETE`, `--method[=]DELETE`, any case, before or after the
/// endpoint). A DELETE, or a method the guard cannot read literally, denies
/// when its endpoint is absent, repeated or not literal, and — for one literal
/// endpoint — when that endpoint names a `secrets` word. A literal non-secret
/// DELETE and every literal non-DELETE pass, so the #8869 GET listing still
/// does. Also refused: `gh secret delete|remove`, a `gh alias set` whose
/// expansion is an `api` DELETE or a `secret delete`, `gh alias import`, and a
/// `curl` DELETE of a `secrets` URL or one it cannot read. `ssh`/`eval`
/// operands and a non-literal shell's `-c` text are judged as commands of
/// their own, up to [`MAX_DEPTH`] deep. A call through a name the command
/// rebinds (`hash -p`, `alias`, a function) is judged as the call it may run
/// ([`rebound_call_deletes`], #10566).
///
/// Fail closed: an unlexable segment that starts one of these calls denies; a
/// `gh api` call with an unknown option or a flag missing its value denies
/// when the command names `secrets` or the call carries a `delete` word or an
/// expansion; nesting past [`MAX_DEPTH`] denies.
/// Test: `denies_a_gh_api_delete_of_any_secret_8875`,
/// `denies_a_delete_whose_endpoint_the_guard_cannot_read_8875`,
/// `denies_the_round_three_forms_8875`,
/// `keeps_the_get_listing_and_literal_non_secret_deletes_8875`,
/// `every_gh_api_delete_arm_fails_closed_8875`,
/// `a_call_through_a_rebound_name_is_refused_10566`.
pub(crate) fn evaluate_gh_api_secret_delete(command: &str) -> Option<String> {
    JUDGES.with(|spent| spent.set(0));
    judge(command, 0, &Rebinds::default()).then(deny_reason)
}

/// [`evaluate_gh_api_secret_delete`] for the command as given, not for the
/// body of a substitution, whose output a shell can run.
///
/// Why: #12361 — a Python edit of the text `` api.delete(`/orgs/${org}/secrets/…`) ``
/// with an escaped quote of its own does not lex as shell, and the unlexable
/// arm then read the word with `${org}` as a rewritten `curl`.
/// What: drops the refusal only when that one reading caused it: the whole
/// command is one quoted here-document fed to `python`/`python3`, it does not
/// lex, it rebinds nothing, the Python can start no program
/// ([`starts_no_program`]), and no watched call is found once a rewritten word
/// no longer counts as `curl`. A rewritten `gh api` pair still refuses.
/// Test: `a_python_edit_with_an_escaped_quote_is_no_delete_12361`,
/// `a_delete_or_an_unread_python_body_still_refuses_12361`.
pub(crate) fn evaluate_top_level_gh_api_secret_delete(command: &str) -> Option<String> {
    evaluate_gh_api_secret_delete(command).filter(|_| !only_edits_text_in_python(command))
}

/// Whether `command` is a Python here-document that only edits text. See
/// [`evaluate_top_level_gh_api_secret_delete`].
fn only_edits_text_in_python(command: &str) -> bool {
    let python = ["python ", "python3 "]
        .iter()
        .any(|program| command.trim_start().starts_with(program));
    python
        && lone_inert_heredoc(command).is_some()
        && tokenize(command).is_err()
        && Rebinds::default().with_scan(command).is_empty()
        && split_heredoc_bodies(command)
            .1
            .iter()
            .all(|body| starts_no_program(body))
        && !watched_call_starts(command, false)
}

/// Re-judges one command may spend (#10566 round 2): an `eval` run is
/// unwrapped into a segment per layer, and each layer re-judged, so the walk
/// would grow as layers to the power of [`MAX_DEPTH`].
const MAX_JUDGES: usize = 4096;

thread_local! {
    /// Re-judges the command under evaluation has spent.
    static JUDGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `command`, reached `depth` re-judges deep under the rebindings
/// `inherited` from the text around it, deletes a secret.
fn judge(command: &str, depth: usize, inherited: &Rebinds) -> bool {
    let spent = JUDGES.with(|n| {
        n.set(n.get() + 1);
        n.get()
    });
    // #8875 round 3: past the cap the guard cannot see the call; #10566: nor
    // past the budget.
    if depth > MAX_DEPTH || spent > MAX_JUDGES {
        return true;
    }
    let secrets_named = names_secrets(command);
    // #10548 P7: only the top-level command, and only one plain command.
    let plain = depth == 0 && one_plain_command(command);
    // #10566: a name the command rebinds may run gh or curl.
    let rebinds = inherited.with_scan(command);
    split_shell_segments(command)
        .iter()
        .any(|segment| segment_deletes_a_secret(segment, secrets_named, plain, depth, &rebinds))
}

/// Whether one segment runs a call the guard must refuse.
fn segment_deletes_a_secret(
    segment: &str,
    secrets_named: bool,
    plain: bool,
    depth: usize,
    rebinds: &Rebinds,
) -> bool {
    // #10566: a substitution body runs under the rebindings around it.
    if !rebinds.is_empty()
        && segment_substitution_spans(segment)
            .iter()
            .any(|(_, body)| judge(body.text(), depth + 1, rebinds))
    {
        return true;
    }
    let Ok(argv) = tokenize(segment) else {
        // #8875 round 3 (owner ruling): an unlexable call is refused outright.
        // #10566: so is one through a rebound name, read with quotes removed.
        let flat: Vec<String> = segment
            .replace(['\'', '"', '\\'], " ")
            .split_whitespace()
            .map(str::to_string)
            .collect();
        return starts_a_watched_call(segment)
            || (!rebinds.is_empty() && rebound_call_deletes(&flat, secrets_named, depth, rebinds));
    };
    reruns_a_refused_command(&argv, depth, rebinds)
        || argv_deletes_a_secret(&argv, secrets_named, plain, depth, false)
        || rebound_call_deletes(&argv, secrets_named, depth, rebinds)
}

/// Whether one argv runs a `gh api|secret|alias` or `curl` call the guard
/// must refuse. `guessed` marks an argv [`rebound_call_deletes`] built: a
/// `gh api` tail gh would reject then denies only when the command names
/// `secrets`, so an ordinary call through an alias is not refused (#10566).
fn argv_deletes_a_secret(
    argv: &[String],
    secrets_named: bool,
    plain: bool,
    depth: usize,
    guessed: bool,
) -> bool {
    let calls = |sub| gh_calls(argv, sub, plain);
    calls("api").any(|(_, tail)| gh_api_deletes(tail, secrets_named, guessed))
        || calls("secret").any(|(sub, tail)| secret_subcommand_deletes(sub, tail))
        || calls("alias").any(|(sub, tail)| alias_defines_a_delete(sub, tail, depth))
        || argv
            .iter()
            .enumerate()
            .any(|(at, w)| possibly_named(w, "curl") && curl_deletes_a_secret(&argv[at + 1..]))
}

/// Whether `gh <rest>`, `gh api <rest>` or `curl <rest>` is a call the guard
/// must refuse, the calls `rest` itself holds aside.
fn fronted_call_deletes(rest: &[String], secrets_named: bool, depth: usize) -> bool {
    let sub_tail = |sub| {
        let (word, tail) = rest.split_first()?;
        possibly_sub(word, sub).then_some((word.as_str(), tail))
    };
    spend(4 * rest.len());
    sub_tail("api").is_some_and(|(_, tail)| gh_api_deletes(tail, secrets_named, true))
        || sub_tail("secret").is_some_and(|(sub, tail)| secret_subcommand_deletes(sub, tail))
        || sub_tail("alias").is_some_and(|(sub, tail)| alias_defines_a_delete(sub, tail, depth))
        || gh_api_deletes(rest, secrets_named, true)
        || curl_deletes_a_secret(rest)
}

/// Whether an unlexable segment starts a `gh api|secret|alias` or `curl` call,
/// read with quotes and backslashes both removed and turned into spaces.
/// #9001: a word the shell rewrites (`$C$R`, `c?rl`) counts as `curl` when
/// the segment names a DELETE of `secrets` — deny-only, closing a gap that
/// predates #9001.
/// Test: `a_heredoc_body_that_spells_gh_or_curl_still_denies_9001`,
/// `a_rewritten_word_without_a_secrets_delete_is_not_a_curl_call_9001`.
fn starts_a_watched_call(segment: &str) -> bool {
    let rewritten_delete =
        names_secrets(segment) && segment.to_ascii_lowercase().contains("delete");
    watched_call_starts(segment, rewritten_delete)
}

/// [`starts_a_watched_call`], where `rewritten_curl` says whether a word the
/// shell rewrites counts as `curl` (#12361).
fn watched_call_starts(segment: &str, rewritten_curl: bool) -> bool {
    [
        segment.replace(['\'', '"', '\\'], ""),
        segment.replace(['\'', '"', '\\'], " "),
    ]
    .iter()
    .any(|flat| {
        let words: Vec<&str> = flat.split_whitespace().collect();
        words
            .iter()
            .any(|w| command_basename(w) == "curl" || (rewritten_curl && is_rewritten(w)))
            || words.windows(2).any(|w| {
                ["api", "secret", "alias"]
                    .iter()
                    .any(|sub| possibly_named(w[0], "gh") && possibly_sub(w[1], sub))
            })
    })
}

/// `ssh`/`eval` operands, and a non-literal shell's `-c` text (`$S -c '…'`),
/// judged as a command of their own.
/// #10566: the operands run under the rebindings the command made.
fn reruns_a_refused_command(argv: &[String], depth: usize, rebinds: &Rebinds) -> bool {
    // #8875 round 2: `ssh host 'gh api …'` runs its operands as a command.
    let runner = argv
        .iter()
        .position(|w| OPERAND_RUNNERS.contains(&command_basename(w).as_str()));
    if runner.is_some_and(|at| judge(&argv[at + 1..].join(" "), depth + 1, rebinds)) {
        return true;
    }
    // #8875 round 3: a shell named by an expansion is no `sh -c` wrapper the
    // segment splitter knows.
    argv.windows(3).any(|w| {
        let c_flag = w[1].starts_with('-') && !w[1].starts_with("--") && w[1].contains('c');
        is_rewritten(&w[0]) && c_flag && judge(&w[2], depth + 1, rebinds)
    })
}

/// The subcommand word and the argv tail after each `gh <sub>` pair in `argv`.
/// #10548 P7: with `plain` ([`one_plain_command`]), an operand pair followed
/// only by plain long flags ([`flags_only`]) is no call.
fn gh_calls<'a>(
    argv: &'a [String],
    sub: &'a str,
    plain: bool,
) -> impl Iterator<Item = (&'a str, &'a [String])> {
    argv.windows(2)
        .enumerate()
        .filter(move |(at, _)| !(plain && *at > 0 && flags_only(&argv[at + 2..])))
        .filter(move |(_, w)| possibly_named(&w[0], "gh") && possibly_sub(&w[1], sub))
        .map(move |(at, w)| {
            // A pair at every word re-reads the rest of the argv.
            spend(4 * (argv.len() - at));
            (w[1].as_str(), &argv[at + 2..])
        })
}

/// Whether a program word could run `name`: by basename, or a word the shell
/// rewrites into it (`$G`, `` `which gh` ``, `g[h]`, `/opt/homebrew/bin/g[h]`).
fn possibly_named(program: &str, name: &str) -> bool {
    command_basename(program) == name || could_rewrite_to(program, name)
}

/// Whether a subcommand word could be `sub`: literally, or rewritten (`$A`,
/// `{api,}`).
fn possibly_sub(word: &str, sub: &str) -> bool {
    word == sub || could_rewrite_to(word, sub)
}

/// Whether the shell's rewrite of `word` could produce `name` (#9006).
///
/// Why: a Python subscript pair such as `d[k] x[0]` in a here-document body
/// read as a rewritten `gh api`, so an inert edit script was refused as a
/// secret DELETE. An expansion, a backtick or a brace can produce any text,
/// but a word whose only rewrite is a glob becomes `name` only by matching it.
/// What: `false` for a word the shell leaves alone; `true` for an expansion,
/// a backtick or a brace; otherwise [`glob_could_match`] on the basename.
/// Test: `a_python_subscript_pair_is_no_gh_api_call_9006`,
/// `a_glob_that_can_spell_gh_still_denies_9006`.
fn could_rewrite_to(word: &str, name: &str) -> bool {
    if !is_rewritten(word) {
        return false;
    }
    word.contains(['$', '`', '{', '}']) || glob_could_match(&command_basename(word), name)
}

/// Whether the glob `pattern` could match the file name `name` (#9006).
///
/// What: deliberately over-approximate. A bracket class stands for any one
/// byte, case is folded (`nocaseglob`), and a pattern carrying any byte
/// outside letters, digits, `.`, `_`, `-`, `*`, `?` and a balanced `[…]` —
/// zsh's `(a|b)`, `<1-9>`, `^`, `#`, `~` — answers `true`, so syntax this
/// reader does not model keeps the deny.
/// Test: `a_glob_that_can_spell_gh_still_denies_9006`.
fn glob_could_match(pattern: &str, name: &str) -> bool {
    let mut tokens: Vec<Option<Option<u8>>> = Vec::new();
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        match b {
            // A run of `*` is one `*`, which keeps the match linear in stars.
            b'*' if tokens.last() == Some(&None) => {}
            b'*' => tokens.push(None),
            b'?' => tokens.push(Some(None)),
            b'[' => match bytes[i + 1..].iter().position(|&c| c == b']') {
                Some(close) if close > 0 => {
                    tokens.push(Some(None));
                    i += close + 1;
                }
                _ => return true,
            },
            c if c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-') => {
                tokens.push(Some(Some(c.to_ascii_lowercase())));
            }
            _ => return true,
        }
        i += 1;
    }
    // Each non-`*` token takes one byte, so more of them than `name` has
    // bytes cannot match.
    if tokens.iter().filter(|t| t.is_some()).count() > name.len() {
        return false;
    }
    wildcard_match(&tokens, name.to_ascii_lowercase().as_bytes())
}

/// Match `tokens` — `None` for `*`, `Some(None)` for any one byte,
/// `Some(Some(b))` for the byte `b` — against all of `text`.
fn wildcard_match(tokens: &[Option<Option<u8>>], text: &[u8]) -> bool {
    match tokens.split_first() {
        None => text.is_empty(),
        Some((None, rest)) => (0..=text.len()).any(|skip| wildcard_match(rest, &text[skip..])),
        Some((Some(atom), rest)) => text.split_first().is_some_and(|(&b, tail)| {
            atom.is_none_or(|want| want == b) && wildcard_match(rest, tail)
        }),
    }
}

/// Whether the shell rewrites a word before the program sees it: an
/// expansion, a glob or a brace.
fn is_rewritten(word: &str) -> bool {
    word.contains(['$', '`', '*', '?', '[', ']', '{', '}'])
}

/// Whether a `gh api` argv tail DELETEs a secret, or one the guard cannot read.
fn gh_api_deletes(tail: &[String], secrets_named: bool, guessed: bool) -> bool {
    let Some((methods, endpoints)) = parse_gh_api(tail) else {
        // #8875: gh rejects this argv, so only a suspicious one is refused.
        let words: Vec<&str> = tail.iter().map(String::as_str).collect();
        return secrets_named || (!guessed && suspicious(&words));
    };
    maybe_delete(&methods)
        && match endpoints.as_slice() {
            [endpoint] if is_literal_endpoint(endpoint) => names_secrets(endpoint),
            // #8875 round 2: an endpoint from xargs/stdin, several, or one the
            // shell rewrites could be a secrets path.
            _ => true,
        }
}

/// Whether one of `methods` is DELETE, or a value the guard cannot read.
fn maybe_delete(methods: &[&str]) -> bool {
    methods
        .iter()
        .any(|m| m.eq_ignore_ascii_case("DELETE") || !is_literal_method(m))
}

/// #8875 round 3: whether a `gh secret` argv tail deletes: any `delete` or
/// `remove` word (the subcommand and its alias, wherever the `-R`/`--env`/
/// `--org` flags sit), or — after a literal `secret` — a rewritten first
/// operand. A rewritten `sub` (`$A $B $C`, a nested `$(echo …`) needs the word.
fn secret_subcommand_deletes(sub: &str, tail: &[String]) -> bool {
    tail.iter()
        .any(|w| matches!(w.as_str(), "delete" | "remove"))
        || (sub == "secret"
            && tail
                .iter()
                .find(|w| !w.starts_with('-'))
                .is_some_and(|w| is_rewritten(w)))
}

/// #8875 round 3: whether a `gh alias` argv tail defines an alias that deletes,
/// or one whose definition the guard cannot read (`import`, `set NAME -`, or a
/// rewritten verb after a literal `alias`).
fn alias_defines_a_delete(sub: &str, tail: &[String], depth: usize) -> bool {
    let shell = tail
        .iter()
        .any(|w| w == "--shell" || (w.starts_with('-') && !w.starts_with("--") && w.contains('s')));
    let words: Vec<&str> = tail
        .iter()
        .map(String::as_str)
        .filter(|w| *w == "-" || !w.starts_with('-'))
        .collect();
    match words.as_slice() {
        ["import", ..] | ["set", _, "-", ..] => true,
        [verb, ..] if sub == "alias" && is_rewritten(verb) => true,
        ["set", _, expansion, ..] => expansion_deletes(expansion, shell, depth),
        _ => false,
    }
}

/// Whether a `gh alias set` expansion runs a DELETE: a shell alias (`!…` or
/// `--shell`) judged as a command, an `api` call with a DELETE or unreadable
/// method, or a `secret delete|remove`.
fn expansion_deletes(expansion: &str, shell: bool, depth: usize) -> bool {
    if let Some(script) = expansion.strip_prefix('!').or(shell.then_some(expansion)) {
        return judge(script, depth + 1, &Rebinds::default());
    }
    let Ok(words) = tokenize(expansion) else {
        return true;
    };
    let secret_delete = words
        .windows(2)
        .any(|w| w[0] == "secret" && matches!(w[1].as_str(), "delete" | "remove"));
    let api_delete = words.first().is_some_and(|w| w == "api")
        && parse_gh_api(&words[1..]).is_none_or(|(methods, _)| maybe_delete(&methods));
    secret_delete || api_delete
}

/// #8875 round 3: whether a `curl` argv tail DELETEs a `secrets` URL, or a URL
/// the guard cannot read (absent, or one the shell or curl's own globbing
/// rewrites). Another option's value that lands among the URLs is harmless:
/// it names no `secrets` word.
fn curl_deletes_a_secret(tail: &[String]) -> bool {
    spend(4 * tail.len());
    let mut methods = Vec::new();
    let mut urls = Vec::new();
    let mut i = 0;
    while let Some(tok) = tail.get(i) {
        i += 1;
        let mut take = |joined| match joined {
            Some(v) => v,
            None => {
                i += 1;
                tail.get(i - 1).map_or("", String::as_str)
            }
        };
        if let Some(long) = tok.strip_prefix("--") {
            let (name, joined) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            match name {
                "request" => methods.push(take(joined)),
                "url" => urls.push(take(joined)),
                _ if CURL_VALUED_LONG.contains(&name) && joined.is_none() => i += 1,
                _ => {}
            }
        } else if let Some(cluster) = tok.strip_prefix('-').filter(|c| !c.is_empty()) {
            let valued = cluster
                .char_indices()
                .find(|(_, c)| *c == 'X' || CURL_VALUED_SHORT.contains(c));
            if let Some((k, letter)) = valued {
                let rest = &cluster[k + 1..];
                let value = take((!rest.is_empty()).then_some(rest));
                if letter == 'X' {
                    methods.push(value);
                }
            }
        } else {
            urls.push(tok.as_str());
        }
    }
    maybe_delete(&methods)
        && (urls.is_empty()
            || urls
                .iter()
                .any(|u| names_secrets(u) || is_rewritten(u) || u.starts_with('~')))
}

/// Whether an unreadable call carries a `delete` word or an expansion.
fn suspicious(words: &[&str]) -> bool {
    words
        .iter()
        .any(|w| w.to_ascii_lowercase().contains("delete") || w.contains(['$', '`']))
}

/// The method values and the endpoint words of a `gh api` argv tail, read as
/// pflag reads it; `None` for an unknown option or a flag missing its value.
fn parse_gh_api(args: &[String]) -> Option<(Vec<&str>, Vec<&str>)> {
    let mut methods = Vec::new();
    let mut endpoints = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let tok = args[i].as_str();
        i += 1;
        if tok == "--" {
            endpoints.extend(args[i..].iter().map(String::as_str));
            break;
        }
        if is_redirect_shaped(tok) {
            // A bare operator (`>`, `2>`, `<`) takes the next word as its file.
            i += usize::from(tok.ends_with(['<', '>']));
            continue;
        }
        let (is_method, joined) = if let Some(long) = tok.strip_prefix("--") {
            let (name, joined) = long
                .split_once('=')
                .map_or((long, None), |(n, v)| (n, Some(v)));
            let name = &tok[..name.len() + 2];
            if GH_API_SWITCHES.contains(&name) {
                continue;
            }
            GH_API_VALUED.contains(&name).then_some(())?;
            (name == "--method", joined)
        } else if let Some(cluster) = tok.strip_prefix('-').filter(|c| !c.is_empty()) {
            // `-i` is gh api's one short switch; the first valued letter takes
            // the rest of the word, past an optional `=`, as its value.
            let mut chars = cluster.trim_start_matches(['i', 'h']).chars();
            let Some(letter) = chars.next() else {
                continue;
            };
            matches!(letter, 'X' | 'H' | 'f' | 'F' | 'q' | 't' | 'p').then_some(())?;
            let rest = chars.as_str();
            let rest = rest.strip_prefix('=').unwrap_or(rest);
            (letter == 'X', (!rest.is_empty()).then_some(rest))
        } else {
            endpoints.push(tok);
            continue;
        };
        let value = match joined {
            Some(v) => v,
            None => {
                i += 1;
                args.get(i - 1)?.as_str()
            }
        };
        if is_method {
            methods.push(value);
        }
    }
    Some((methods, endpoints))
}

/// Whether a method value is a plain word; `"$M"` or `""` could be DELETE.
fn is_literal_method(method: &str) -> bool {
    !method.is_empty() && method.bytes().all(|b| b.is_ascii_alphabetic())
}

/// Whether `text`, de-quoted, percent-decoded and lower-cased, carries the word
/// `secrets` between non-alphanumeric bytes (`…/secrets/N`, `organization-secrets`).
fn names_secrets(text: &str) -> bool {
    let decoded = percent_decode(&text.replace(['\'', '"', '\\'], "")).to_ascii_lowercase();
    decoded
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|word| word == "secrets")
}

/// `text` with each `%XX` escape decoded; a malformed escape is kept as is.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok());
        match hex
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether an endpoint word reaches gh as written: no expansion (`$`, `$'…'`,
/// backtick), no glob, no brace expansion other than gh's `{owner}`/`{repo}`/
/// `{branch}` placeholders, no leading `~`, and a `?` only as a query mark.
fn is_literal_endpoint(endpoint: &str) -> bool {
    let unplaced = ["{owner}", "{repo}", "{branch}"]
        .iter()
        .fold(endpoint.to_string(), |text, p| text.replace(p, ""));
    let query_ok = endpoint
        .split_once('?')
        .is_none_or(|(_, query)| !query.contains(['/', '?']));
    query_ok
        && !endpoint.starts_with('~')
        && !unplaced.contains(['$', '`', '*', '[', ',', '{', '}'])
}

/// The #8875 refusal; it never echoes the command.
fn deny_reason() -> String {
    "a `gh api` DELETE of a GitHub secret (`…/secrets/NAME` of a repo, org, user or \
     environment, Actions, Dependabot or Codespaces) is refused (issue #8875) — it destroys a \
     secret other workflows depend on. A GET that lists secret names is still allowed (issue \
     #8869). A `gh api` DELETE whose endpoint this guard cannot read literally (a variable, \
     `$'…'`, a brace or glob, or one fed in by `xargs`), or whose method it cannot read, is \
     refused too; write the endpoint out literally. So are `gh secret delete`, a `gh alias` \
     that runs a DELETE, a `curl` DELETE of a secrets URL, and a `gh api`, `gh secret`, \
     `gh alias` or `curl` call this guard cannot parse. Ask the operator to delete a secret."
        .to_string()
}

#[cfg(test)]
#[path = "pm_guard_secret_gh_api_delete_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "pm_guard_secret_rebound_tests.rs"]
mod rebound_tests;
