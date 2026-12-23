//! The directory a wrapper option moves its program to: `env -C DIR`,
//! `sudo -D DIR`.
//!
//! Why: such a program resolves its relative operands in that directory, so a
//! reader that places them in the hook's directory judges another file.
//! What: [`program_dirs`] walks one segment's words past its body keywords,
//! assignments and wrappers, and names each directory option on the way, the
//! outermost first: separate, attached and `=` values, short clusters, GNU
//! unique prefixes of `--chdir`, the `g`-prefixed `env`, and an option inside
//! an `env -S` string. `sudo -i` starts in a home the command does not show,
//! so it is an unnamed directory. Past an option no grammar here measures, the
//! rest of the words is searched for one of these spellings. The shell's own
//! redirections stay in the hook's directory, so the caller judges a write in
//! both.
//! Test: `pm_guard_trust_anchor_work_dir_tests.rs`
//! (`a_program_directory_option_places_relative_writes_followup`,
//! `an_unknown_program_directory_judges_the_name_followup`,
//! `an_ordinary_program_directory_stays_allowed_followup`).

use super::{program_lead, program_name, tokenize};
use crate::commands::hook_rewrite::is_env_assignment;
use crate::commands::program_word::skip_one_wrapper;

/// One directory option's value; `None` when the command does not show it.
type Dir = Option<String>;

/// The wrappers that take a directory option.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mover {
    Env,
    Sudo,
}

impl Mover {
    /// The mover a program word names.
    fn of(word: &str) -> Option<Self> {
        match program_name(word.trim_start_matches(['(', '{'])) {
            "env" | "genv" => Some(Self::Env),
            "sudo" => Some(Self::Sudo),
            _ => None,
        }
    }

    /// What the short option `c` takes.
    fn short(self, c: char) -> Takes {
        match (self, c) {
            (Self::Env, 'C') | (Self::Sudo, 'D') => Takes::Dir,
            (Self::Env, 'S') => Takes::Words,
            (Self::Sudo, 'i') => Takes::Home,
            (Self::Env, 'u' | 'P' | 'a' | 'L' | 'U') => Takes::Value,
            (Self::Sudo, 'C' | 'g' | 'h' | 'p' | 'R' | 'r' | 'T' | 't' | 'U' | 'u' | 'a' | 'c') => {
                Takes::Value
            }
            (Self::Env, '0' | 'i' | 'v') => Takes::Nothing,
            (Self::Sudo, 'A' | 'b' | 'B' | 'E' | 'H' | 'k' | 'K' | 'n' | 'N' | 'P' | 'S' | 's') => {
                Takes::Nothing
            }
            _ => Takes::Unknown,
        }
    }

    /// What the long option `name` takes, a unique prefix included.
    fn long(self, name: &str) -> Takes {
        let is = |full: &str, min: usize| name.len() >= min && full.starts_with(name);
        match self {
            Self::Env if is("--chdir", 3) => Takes::Dir,
            Self::Env if is("--split-string", 3) => Takes::Words,
            Self::Env if is("--unset", 3) || is("--argv0", 3) => Takes::Value,
            Self::Env if is("--ignore-environment", 3) || is("--null", 3) || is("--debug", 4) => {
                Takes::Nothing
            }
            Self::Sudo if is("--chdir", 5) => Takes::Dir,
            Self::Sudo if is("--login", 4) => Takes::Home,
            Self::Sudo if SUDO_VALUED.iter().any(|full| is(full, 4)) => Takes::Value,
            Self::Sudo if SUDO_FLAGS.iter().any(|full| is(full, 4)) => Takes::Nothing,
            _ => Takes::Unknown,
        }
    }
}

/// `sudo`'s other long options that take a value.
const SUDO_VALUED: [&str; 9] = [
    "--chroot",
    "--close-from",
    "--command-timeout",
    "--group",
    "--host",
    "--other-user",
    "--prompt",
    "--role",
    "--user",
];

/// `sudo`'s long options that take none, or only an attached one.
const SUDO_FLAGS: [&str; 10] = [
    "--askpass",
    "--background",
    "--bell",
    "--non-interactive",
    "--preserve-env",
    "--preserve-groups",
    "--remove-timestamp",
    "--reset-timestamp",
    "--set-home",
    "--shell",
];

/// What one option consumes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Takes {
    /// Nothing.
    Nothing,
    /// A value of no interest here.
    Value,
    /// The directory the program runs in.
    Dir,
    /// A string whose words replace it (`env -S`).
    Words,
    /// Nothing; the program starts in a home directory (`sudo -i`).
    Home,
    /// Not measured.
    Unknown,
}

/// Each directory option before the program `argv` runs, the outermost first.
///
/// Why/What: see the module doc.
pub(super) fn program_dirs(argv: &[String]) -> Vec<Dir> {
    let mut out = Vec::new();
    // Every other segment is left without a copy of its words.
    if !argv
        .iter()
        .any(|word| word.contains("env") || word.contains("sudo"))
    {
        return out;
    }
    let mut words = argv[program_lead(argv)..].to_vec();
    let mut at = 0;
    while let Some(word) = words.get(at) {
        if is_env_assignment(word) {
            at += 1;
            continue;
        }
        if let Some(mover) = Mover::of(word) {
            let (next, measured) = options(mover, &mut words, at + 1, &mut out);
            at = next;
            if !measured {
                loose(&words[at..], &mut out);
                break;
            }
            continue;
        }
        match skip_one_wrapper(&words, at) {
            Some(Ok(next)) => at = next,
            Some(Err(_)) => {
                loose(&words[at + 1..], &mut out);
                break;
            }
            None => break,
        }
    }
    out
}

/// Read `mover`'s options from `words[at..]`, pushing each directory onto
/// `out`; the index past them, and whether every option was measured.
fn options(
    mover: Mover,
    words: &mut Vec<String>,
    mut at: usize,
    out: &mut Vec<Dir>,
) -> (usize, bool) {
    let mut measured = true;
    while let Some(word) = words.get(at).filter(|w| w.starts_with('-')).cloned() {
        at += 1;
        if word == "--" {
            break;
        }
        let (takes, attached) = if word.starts_with("--") {
            let (name, value) = match word.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (word.as_str(), None),
            };
            (mover.long(name), value)
        } else {
            cluster(mover, &word, out)
        };
        let takes_word = matches!(takes, Takes::Value | Takes::Dir | Takes::Words);
        let value = match attached {
            None if takes_word => {
                at += 1;
                words.get(at - 1).cloned()
            }
            attached => attached,
        };
        match takes {
            Takes::Dir => out.push(value),
            Takes::Home => out.push(None),
            Takes::Words => {
                let value = value.unwrap_or_default();
                let split = tokenize(&value)
                    .unwrap_or_else(|_| value.split_whitespace().map(str::to_owned).collect());
                let from = at.min(words.len());
                words.splice(from..from, split);
            }
            Takes::Unknown => measured = false,
            Takes::Nothing | Takes::Value => {}
        }
    }
    (at.min(words.len()), measured)
}

/// The option that ends the short cluster `word`, and its attached value;
/// `sudo -i` inside one is recorded on the way.
fn cluster(mover: Mover, word: &str, out: &mut Vec<Dir>) -> (Takes, Option<String>) {
    let mut last = Takes::Nothing;
    for (at, c) in word.char_indices().skip(1) {
        match mover.short(c) {
            Takes::Nothing => {}
            Takes::Home => out.push(None),
            Takes::Unknown => last = Takes::Unknown,
            takes => {
                let rest = &word[at + c.len_utf8()..];
                return (takes, (!rest.is_empty()).then(|| rest.to_owned()));
            }
        }
    }
    (last, None)
}

/// Every directory option `words` could hold, read without a grammar.
fn loose(words: &[String], out: &mut Vec<Dir>) {
    for (at, word) in words.iter().enumerate() {
        let (name, attached) = match word.split_once('=') {
            Some((name, value)) if word.starts_with("--") => (name, Some(value)),
            _ => (word.as_str(), None),
        };
        let short = || {
            (!word.starts_with("--")).then_some(())?;
            word.strip_prefix('-')?
                .split_once(['C', 'D'])
                .map(|(_, rest)| rest)
        };
        let value = if name.len() >= 5 && "--chdir".starts_with(name) {
            attached
        } else if let Some(rest) = short() {
            (!rest.is_empty()).then_some(rest)
        } else {
            continue;
        };
        out.push(
            value
                .map(str::to_owned)
                .or_else(|| words.get(at + 1).cloned()),
        );
    }
}
