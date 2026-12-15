//! The files a copy verb or an in-place edit writes, for the main-checkout
//! write boundary (#7228 Tier A).
//!
//! Why: `cp`, `mv`, `install`, `rsync`, `dd of=` and `sed -i` name their
//! destination as an ordinary argument, so [`super::write_targets`] read no
//! target from them and an agent standing in its worktree copied source back
//! into the shared main checkout by absolute path. Their argv grammar is
//! already parsed for the trust-anchor rule ([`super::anchor_verbs`]); this
//! module reuses that parse and keeps only the boundary's question — WHICH
//! FILE lands where. A source is a read and is never returned.
//! What: [`verb_write_targets`] finds the segment's program past env
//! assignments and wrappers and returns, per verb: the destination file, or —
//! when the destination is a directory (`-t`, a trailing `/`, `.`/`..`, or a
//! directory on disk per `is_dir`) — `<dest>/<name>` for each source; each
//! `install -d` directory; each `dd of=` file; each `sed -i` file operand. A
//! remote `rsync` destination writes no local file. A source copied by its
//! CONTENTS (`src/`, `src/.`) adds no name, since the files it holds are not
//! in the argv.
//! #13078: also each `touch` operand; each `tar` extraction member under the
//! `-C`/`--directory` in force, and that directory; each `curl -o`/`--output`
//! file and, under `-O`, each URL's last path segment, placed by
//! `--output-dir`; and every write of a `find -exec` command, read as a
//! command of its own. The program is found past a `case … in x)` head, an
//! arm's `pattern)` and the body keywords ([`program_lead`]).
//!
//! Fail closed, matching an unlexable `tee`: a segment whose program is one of
//! these verbs and that does not tokenize is [`UnplaceableWrite`], and the
//! boundary denies it. Bash rejects the same unbalanced quoting, so the
//! refusal costs no command that would have run. A verb that names NO
//! destination (`cp a`, `dd if=x`) writes nothing and yields nothing; a
//! destination behind an unexpanded variable goes to the boundary's own #7838
//! rule, exactly as a redirect target does.
//!
//! Residual: operands an `xargs` appends or a `find -exec` substitutes for
//! `{}` are not in the argv; a recursive copy of a directory, and a `tar`
//! extraction naming no member, name only the directory, not the files under
//! it; a `-execdir` relative path is read against the hook cwd; `ln`,
//! `perl -i`, `curl -D`/`-c`, `find -fprint`, `rsync --write-batch` and
//! `sed`'s `w` command are not read.
//! Test: `write_targets_read_*`, `write_targets_never_name_a_copy_source`,
//! `write_targets_refuse_a_write_verb_that_does_not_lex`,
//! `write_targets_expand_an_existing_directory_destination`,
//! `write_targets_place_or_refuse_a_new_write_verb_13078`.

use std::cell::Cell;

use super::anchor_verbs::{
    CopyArgs, Verb, copies_contents, operands, program_name, sed_edits, source_name,
};
use super::bash_tokens::tokenize;
use super::heredoc::split_heredoc_bodies;
use super::write_targets::{UnplaceableWrite, shell_write_targets};
use crate::commands::hook_rewrite::{shlex_words, strip_wrapper_prefix};

/// A write verb whose arguments do not lex (#7228, #13078).
const UNLEXABLE_WRITE_VERB: UnplaceableWrite = "a `cp`/`mv`/`install`/`rsync`/`dd`/`sed`/`touch`/\
     `tar`/`curl`/`find` whose arguments do not lex";

/// A `find -exec` nested deeper than [`MAX_FIND_DEPTH`] (#13078).
const NESTED_FIND: UnplaceableWrite = "a `find -exec` nested deeper than the guard follows";

/// The deepest `find -exec` body this module reads (#13078): each one is read
/// through [`shell_write_targets`], which starts its own depth count.
const MAX_FIND_DEPTH: usize = 8;

thread_local! {
    /// #13078: how many `find -exec` bodies this thread is reading now.
    static FIND_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Shell keywords that open a body whose next word is a program (#12419).
const BODY_KEYWORDS: [&str; 9] = [
    "!", "{", "if", "then", "else", "elif", "do", "while", "until",
];

/// The verbs whose destination this module reads.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteVerb {
    Copy(Verb),
    Rsync,
    Dd,
    Sed,
    // #13078: the four verbs below.
    Touch,
    Tar,
    Curl,
    Find,
}

/// The [`WriteVerb`] a program word names, GNU `g`-prefixed spellings included.
fn write_verb(word: &str) -> Option<WriteVerb> {
    match program_name(word) {
        "cp" | "gcp" => Some(WriteVerb::Copy(Verb::Cp)),
        "mv" | "gmv" => Some(WriteVerb::Copy(Verb::Mv)),
        "install" | "ginstall" => Some(WriteVerb::Copy(Verb::Install)),
        "rsync" => Some(WriteVerb::Rsync),
        "dd" | "gdd" => Some(WriteVerb::Dd),
        "sed" | "gsed" => Some(WriteVerb::Sed),
        "touch" | "gtouch" => Some(WriteVerb::Touch),
        "tar" | "gtar" | "bsdtar" => Some(WriteVerb::Tar),
        "curl" => Some(WriteVerb::Curl),
        "find" | "gfind" => Some(WriteVerb::Find),
        _ => None,
    }
}

/// How many leading words of `argv` come before the program it runs.
///
/// Why (#13078): a `case … in x)` arm and a `then`/`else`/`do` body run the
/// word after their head, so a reader that took the head for the program read
/// no write there. Skipping a word that is not really a head only reads more.
/// What: each [`BODY_KEYWORDS`] word (#12419), each word ending in `)` (an
/// arm's pattern after `;;`), and a `case WORD in` head through the first word
/// after it that ends in `)`.
/// Test: `write_targets_read_a_verb_in_a_case_arm_or_body_13078`,
/// `a_case_arm_write_onto_an_anchor_is_denied_13078`.
pub(super) fn program_lead<T: AsRef<str>>(argv: &[T]) -> usize {
    let word = |at: usize| argv.get(at).map(AsRef::<str>::as_ref);
    let mut at = 0;
    while let Some(w) = word(at) {
        if BODY_KEYWORDS.contains(&w) || w.ends_with(')') {
            at += 1;
        } else if w == "case" && word(at + 2) == Some("in") {
            at += 3;
            let rest = &argv[at..];
            if let Some(end) = rest.iter().position(|w| w.as_ref().ends_with(')')) {
                at += end + 1;
            }
        } else {
            break;
        }
    }
    at
}

/// The program an UNLEXABLE segment names past its [`program_lead`] and
/// wrappers, read off the plain word split (#13078), as a basename.
pub(super) fn lead_program_word(segment: &str) -> Option<String> {
    let words = shlex_words(segment);
    let rest = &words[program_lead(&words)..];
    let at = strip_wrapper_prefix(rest)?;
    rest.get(at).map(|word| program_name(word).to_string())
}

/// The files ONE segment writes through a copy verb, `dd of=`, `sed -i`, or
/// (#13078) `touch`, `tar`, `curl` or `find -exec`.
///
/// Why/What: see the module doc. `is_dir` answers whether a bare destination
/// is an existing directory; the boundary resolves it against the hook cwd.
/// Test: `write_targets_read_cp_and_mv_destination`,
/// `write_targets_read_sed_i_operands`,
/// `write_targets_refuse_a_write_verb_that_does_not_lex`,
/// `write_targets_read_touch_operands_13078`,
/// `write_targets_read_tar_extract_destination_13078`,
/// `write_targets_read_curl_output_13078`,
/// `write_targets_read_find_exec_writes_13078`,
/// `write_targets_place_or_refuse_a_new_write_verb_13078`.
pub(super) fn verb_write_targets(
    segment: &str,
    is_dir: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, UnplaceableWrite> {
    let argv = match tokenize(&split_heredoc_bodies(segment).0) {
        Ok(argv) => argv,
        // #7228: fail closed, as an unlexable `tee` does.
        // #13078: past a `case` arm or body keyword too.
        Err(_) if lead_program_word(segment).is_some_and(|w| write_verb(&w).is_some()) => {
            return Err(UNLEXABLE_WRITE_VERB);
        }
        Err(_) => return Ok(Vec::new()),
    };
    // #13078: a `case … in x)` arm or a `then`/`else`/`do` body runs the word
    // after its head.
    let lead = program_lead(&argv);
    let at = strip_wrapper_prefix(&argv[lead..])
        .map(|at| at + lead)
        .or_else(|| argv.iter().position(|word| write_verb(word).is_some()));
    let Some((at, verb)) = at.and_then(|at| Some((at, write_verb(argv.get(at)?)?))) else {
        return Ok(Vec::new());
    };
    let args = operands(&argv[at + 1..]);
    Ok(match verb {
        WriteVerb::Copy(verb) => copy_targets(verb, &args, is_dir),
        WriteVerb::Rsync => rsync_targets(&args, is_dir),
        WriteVerb::Dd => args
            .iter()
            .filter_map(|word| word.strip_prefix("of="))
            .map(str::to_string)
            .collect(),
        WriteVerb::Sed => sed_edits(&args).unwrap_or_default(),
        WriteVerb::Touch => operands_of(&option_words(&args, "Adrt", TOUCH_VALUE_OPTIONS)),
        WriteVerb::Tar => tar_targets(&args),
        WriteVerb::Curl => curl_targets(&args),
        WriteVerb::Find => find_exec_targets(&args, is_dir)?,
    })
}

/// One word of an option walk ([`option_words`]).
#[derive(Debug, PartialEq, Eq)]
enum OptWord {
    /// An operand.
    Operand(String),
    /// An option that takes no value, one per letter of a short cluster
    /// (`-x`, `--extract`); also a valued option whose value is missing.
    Flag(String),
    /// An option and its value (`-C dir`, `-Cdir`, `--directory=dir`).
    Value(String, String),
}

/// `args` read as options and operands (#13078; `rsync` reads its operands
/// through it too).
///
/// Why: `touch`, `tar` and `curl` each hide a write in an option value or an
/// operand, and a misread option value must only ever add a target.
///
/// What: before `--`, a `--name=value` word is a value; a `--name` in
/// `long_values` takes the next word; in a short cluster `-abc` each letter is
/// a flag up to the first letter in `short_values`, which takes the rest of
/// the cluster, or the next word when it ends the cluster. Every other word is
/// an operand. A letter listed as valued that is not would hide an operand, so
/// the lists hold only letters every implementation reads as valued; an
/// unlisted valued letter only adds an operand.
fn option_words(args: &[String], short_values: &str, long_values: &[&str]) -> Vec<OptWord> {
    let (mut out, mut options, mut words) = (Vec::new(), true, args.iter());
    let valued = |name: String, value: Option<&String>| match value {
        Some(value) => OptWord::Value(name, value.clone()),
        None => OptWord::Flag(name),
    };
    while let Some(word) = words.next() {
        if options && word == "--" {
            options = false;
        } else if options && word.starts_with("--") {
            out.push(match word.split_once('=') {
                Some((name, value)) => OptWord::Value(name.to_string(), value.to_string()),
                None if long_values.contains(&word.as_str()) => valued(word.clone(), words.next()),
                None => OptWord::Flag(word.clone()),
            });
        } else if options && word.starts_with('-') && word.len() > 1 {
            let letters = &word[1..];
            let split = letters
                .char_indices()
                .find(|(_, c)| short_values.contains(*c));
            let flags = split.map_or(letters, |(at, _)| &letters[..at]);
            out.extend(flags.chars().map(|c| OptWord::Flag(format!("-{c}"))));
            if let Some((at, c)) = split {
                let glued = letters[at + c.len_utf8()..].to_string();
                let value = if glued.is_empty() {
                    words.next().cloned()
                } else {
                    Some(glued)
                };
                out.push(valued(format!("-{c}"), value.as_ref()));
            }
        } else {
            out.push(OptWord::Operand(word.clone()));
        }
    }
    out
}

/// The operands of an option walk.
fn operands_of(words: &[OptWord]) -> Vec<String> {
    words
        .iter()
        .filter_map(|word| match word {
            OptWord::Operand(operand) => Some(operand.clone()),
            _ => None,
        })
        .collect()
}

/// The values of every `names` option in an option walk, in order.
fn values_of(words: &[OptWord], names: &[&str]) -> Vec<String> {
    words
        .iter()
        .filter_map(|word| match word {
            OptWord::Value(name, value) if names.contains(&name.as_str()) => Some(value.clone()),
            _ => None,
        })
        .collect()
}

/// Whether an option walk holds any of `names` as a flag.
fn has_flag(words: &[OptWord], names: &[&str]) -> bool {
    words
        .iter()
        .any(|word| matches!(word, OptWord::Flag(name) if names.contains(&name.as_str())))
}

/// `touch`'s long options that take the next word (#13078).
const TOUCH_VALUE_OPTIONS: &[&str] = &["--date", "--reference", "--time"];

/// `tar`'s short options that take a value in GNU tar and bsdtar alike.
const TAR_VALUE_LETTERS: &str = "bCfITX";

/// `tar`'s long options that take the next word (#13078).
const TAR_VALUE_OPTIONS: &[&str] = &[
    "--directory",
    "--file",
    "--files-from",
    "--exclude-from",
    "--exclude",
];

/// `tar` modes that write nothing under `-C` (#13078).
const TAR_READ_MODES: &[&str] = &[
    "-c",
    "-t",
    "-r",
    "-u",
    "-A",
    "-d",
    "--create",
    "--list",
    "--append",
    "--update",
    "--catenate",
    "--concatenate",
    "--diff",
    "--compare",
    "--delete",
];

/// The files a `tar` extraction writes (#13078).
///
/// What: nothing when a create, list, append, update or diff mode is set and
/// no `-x`; otherwise each `-C`/`--directory` value, and each member operand
/// joined under every such directory — and as written too when it precedes the
/// first. A dashless first word is read as old-style letters whose valued
/// ones take the next words in turn (`tar xfC a.tar dir`). An unknown mode
/// reads as an extraction, so a misread only names more.
fn tar_targets(args: &[String]) -> Vec<String> {
    let words = tar_words(args);
    let extracts = has_flag(&words, &["-x", "--extract", "--get"]);
    if !extracts && has_flag(&words, TAR_READ_MODES) {
        return Vec::new();
    }
    let dirs = values_of(&words, &["-C", "--directory"]);
    let (mut out, mut before_dir) = (Vec::new(), true);
    for word in &words {
        match word {
            OptWord::Value(name, dir) if name == "-C" || name == "--directory" => {
                before_dir = false;
                out.push(dir.clone());
            }
            OptWord::Operand(member) => {
                if before_dir {
                    out.push(member.clone());
                }
                let member = member.trim_start_matches('/');
                out.extend(dirs.iter().map(|dir| under(dir, member)));
            }
            _ => {}
        }
    }
    out
}

/// `tar`'s option walk, with an old-style dashless first word expanded.
fn tar_words(args: &[String]) -> Vec<OptWord> {
    let Some(letters) = args
        .first()
        .filter(|word| !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()))
    else {
        return option_words(args, TAR_VALUE_LETTERS, TAR_VALUE_OPTIONS);
    };
    let mut rest = args[1..].iter();
    let mut out: Vec<OptWord> = letters
        .chars()
        .map(|c| {
            let value = TAR_VALUE_LETTERS.contains(c).then(|| rest.next()).flatten();
            match value {
                Some(value) => OptWord::Value(format!("-{c}"), value.clone()),
                None => OptWord::Flag(format!("-{c}")),
            }
        })
        .collect();
    let rest: Vec<String> = rest.cloned().collect();
    out.extend(option_words(&rest, TAR_VALUE_LETTERS, TAR_VALUE_OPTIONS));
    out
}

/// `file` under directory `dir`.
fn under(dir: &str, file: &str) -> String {
    format!("{}/{file}", dir.trim_end_matches('/'))
}

/// `curl`'s short options that take a value.
const CURL_VALUE_LETTERS: &str = "AbcCdDeEFHKmoPQrtTuUwxXyYz";

/// `curl`'s long options this module reads that take the next word.
const CURL_VALUE_OPTIONS: &[&str] = &["--output", "--output-dir", "--url"];

/// The files a `curl` writes (#13078).
///
/// What: each `-o`/`--output` value but `-`; under `-O`, `--remote-name` or
/// `--remote-name-all`, the last path segment of every URL operand and
/// `--url`; each placed under the last `--output-dir` unless absolute. A
/// non-URL operand under `-O` names nothing; any misread names more.
fn curl_targets(args: &[String]) -> Vec<String> {
    let words = option_words(args, CURL_VALUE_LETTERS, CURL_VALUE_OPTIONS);
    let dir = values_of(&words, &["--output-dir"]).pop();
    let place = |file: &str| match &dir {
        Some(dir) if !file.starts_with('/') => under(dir, file),
        _ => file.to_string(),
    };
    let mut out: Vec<String> = values_of(&words, &["-o", "--output"])
        .iter()
        .filter(|file| file.as_str() != "-")
        .map(|file| place(file))
        .collect();
    if has_flag(&words, &["-O", "--remote-name", "--remote-name-all"]) {
        let urls = operands_of(&words)
            .into_iter()
            .chain(values_of(&words, &["--url"]));
        out.extend(urls.filter_map(|url| remote_name(&url).map(&place)));
    }
    out
}

/// The file name `curl -O` gives `url`: its last path segment, query and
/// fragment dropped; `None` when the URL has no path or ends in `/`.
fn remote_name(url: &str) -> Option<&str> {
    let url = url.split(['?', '#']).next()?;
    let url = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (_, path) = url.split_once('/')?;
    path.rsplit('/').next().filter(|name| !name.is_empty())
}

/// Every write of each `-exec`/`-execdir`/`-ok`/`-okdir` command (#13078).
///
/// What: the words after each up to `;`, or a `+` right after `{}`, re-joined
/// with shell quoting and read by [`shell_write_targets`], so the command's
/// own verbs, redirects in an `sh -c` string, and nested `find` are read.
/// Fail closed: a body that cannot be joined, or nesting past
/// [`MAX_FIND_DEPTH`], cannot be placed. A missing terminator reads to the
/// end; an empty command names nothing.
fn find_exec_targets(
    args: &[String],
    is_dir: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, UnplaceableWrite> {
    let depth = FIND_DEPTH.with(|d| d.get()) + 1;
    if depth > MAX_FIND_DEPTH {
        return Err(NESTED_FIND);
    }
    FIND_DEPTH.with(|d| d.set(depth));
    let result = exec_bodies(args, is_dir);
    FIND_DEPTH.with(|d| d.set(depth - 1));
    result
}

/// [`find_exec_targets`] at one depth.
fn exec_bodies(
    args: &[String],
    is_dir: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>, UnplaceableWrite> {
    let (mut out, mut words) = (Vec::new(), args.iter());
    while let Some(word) = words.next() {
        if !matches!(word.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
            continue;
        }
        let mut body: Vec<&str> = Vec::new();
        for word in words.by_ref() {
            if word == ";" || (word == "+" && body.last() == Some(&"{}")) {
                break;
            }
            body.push(word);
        }
        if body.is_empty() {
            continue;
        }
        let command = shlex::try_join(body).map_err(|_| UNLEXABLE_WRITE_VERB)?;
        out.extend(shell_write_targets(&command, is_dir)?);
    }
    Ok(out)
}

/// The files a `cp`/`mv`/`install` writes: see [`landing_paths`].
fn copy_targets(verb: Verb, args: &[String], is_dir: &dyn Fn(&str) -> bool) -> Vec<String> {
    let parsed = CopyArgs::parse(verb, args);
    if parsed.dirs {
        return parsed.positional;
    }
    let (dest, sources) = match (&parsed.target_dir, parsed.positional.split_last()) {
        (Some(dir), _) => (dir.as_str(), parsed.positional.as_slice()),
        (None, Some((dest, sources))) if !sources.is_empty() => (dest.as_str(), sources),
        _ => return Vec::new(),
    };
    let into_dir = parsed.target_dir.is_some();
    let names = names_of(sources, parsed.parents);
    landing_paths(dest, &names, into_dir, parsed.no_target, is_dir)
}

/// The value-taking `rsync` options, which must not be read as operands.
const RSYNC_VALUE_OPTIONS: &[&str] = &[
    "--exclude",
    "--include",
    "--filter",
    "--exclude-from",
    "--include-from",
    "--files-from",
    "--rsh",
    "--rsync-path",
    "--log-file",
    "--log-file-format",
    "--out-format",
    "--backup-dir",
    "--suffix",
    "--temp-dir",
    "--compare-dest",
    "--copy-dest",
    "--link-dest",
    "--partial-dir",
    "--chmod",
    "--chown",
    "--usermap",
    "--groupmap",
    "--max-size",
    "--min-size",
    "--max-delete",
    "--timeout",
    "--contimeout",
    "--port",
    "--password-file",
    "--bwlimit",
    "--block-size",
    "--modify-window",
    "--compress-level",
    "--skip-compress",
    "--address",
    "--sockopts",
    "--info",
    "--debug",
    "--iconv",
    "--write-batch",
    "--only-write-batch",
    "--read-batch",
    "--protocol",
    "--remote-option",
];

/// The files an `rsync` writes locally.
///
/// What: options before `--` are skipped, with the value of a short `-e -f
/// -B -T -M` or a [`RSYNC_VALUE_OPTIONS`] long option consumed; the last
/// operand is the destination when there are two or more. A remote
/// destination (`host:path`, `rsync://`) writes nothing here.
fn rsync_targets(args: &[String], is_dir: &dyn Fn(&str) -> bool) -> Vec<String> {
    // #13078: the walk `touch`, `tar` and `curl` share.
    let positional = operands_of(&option_words(args, "efBTM", RSYNC_VALUE_OPTIONS));
    let Some((dest, sources)) = positional.split_last() else {
        return Vec::new();
    };
    if sources.is_empty() || is_remote(dest) {
        return Vec::new();
    }
    landing_paths(dest, &names_of(sources, false), false, false, is_dir)
}

/// Whether an rsync operand names another host: `rsync://`, or a `:` before
/// any `/`.
fn is_remote(operand: &str) -> bool {
    operand.starts_with("rsync://") || operand.split('/').next().is_some_and(|s| s.contains(':'))
}

/// The name each source takes inside a destination directory; a source
/// copied by its contents names nothing.
fn names_of(sources: &[String], parents: bool) -> Vec<String> {
    sources
        .iter()
        .filter(|source| !copies_contents(source))
        .map(|source| source_name(source, parents))
        .collect()
}

/// Where a copy into `dest` lands.
///
/// What: `<dest>/<name>` for each name when `dest` is a directory — `into_dir`
/// (`-t`), a trailing `/`, `.`/`..`, or `is_dir(dest)` — unless `no_target`
/// (`-T`) says `dest` is the file itself; otherwise `dest`.
fn landing_paths(
    dest: &str,
    names: &[String],
    into_dir: bool,
    no_target: bool,
    is_dir: &dyn Fn(&str) -> bool,
) -> Vec<String> {
    let spelled_dir = dest.ends_with('/')
        || matches!(dest, "." | "..")
        || dest.ends_with("/.")
        || dest.ends_with("/..");
    if no_target || !(into_dir || spelled_dir || is_dir(dest)) {
        return vec![dest.to_string()];
    }
    let base = dest.trim_end_matches('/');
    names.iter().map(|name| format!("{base}/{name}")).collect()
}

// #13078: the touch, tar, curl, find -exec and case-arm rows.
#[cfg(test)]
#[path = "write_verbs_tests.rs"]
mod tests;
