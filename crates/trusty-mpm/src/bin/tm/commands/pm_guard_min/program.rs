//! Which program an argv runs (#14108).
//!
//! Why: a wrapper, a precommand modifier or a word of the shell may stand
//! ahead of the program, and rule 1 judges the program.
//! What: [`strip_wrappers`] drops the wrappers whose options it knows.
//! [`inner_commands`] looks for a program behind a first word that is not known.
//! [`scripts`] names the text a program runs as a script.
//! Test: `rules_forms_tests.rs`.

use super::facts::Word;

/// Programs whose arguments are data, names or commands for another host, so a
/// word there that looks like a writer is none. Every other first word may run
/// what stands behind it ([`inner_commands`]).
const NO_RUNNERS: [&str; 45] = [
    ":", "[", "awk", "brew", "cargo", "cat", "diff", "docker", "echo", "egrep", "fgrep", "file",
    "gh", "git", "grep", "head", "help", "jq", "kubectl", "less", "ls", "make", "man", "node",
    "npm", "pip", "pip3", "pnpm", "printf", "python", "python3", "rg", "rsync", "scp", "ssh",
    "stat", "tail", "tar", "tctl", "test", "tm", "type", "wc", "which", "yarn",
];

/// The programs rule 1 reads: the writers of [`super::rules::write_targets`]
/// and those that run a script argument.
const JUDGED: [&str; 19] = [
    "tee", "rm", "unlink", "truncate", "shred", "cp", "mv", "install", "ln", "sed", "perl",
    "plutil", "dd", "bash", "sh", "zsh", "dash", "eval", "trap",
];

/// The last path component of a program word, without the `=` that makes zsh
/// look the program up.
pub(super) fn basename(word: &str) -> &str {
    let word = word.strip_prefix('=').unwrap_or(word);
    word.rsplit('/').next().unwrap_or(word)
}

/// Drop leading wrappers that run their argument list as the real command.
///
/// Why: see the module doc.
/// What: `sudo`, `env`, `exec` and their like with their options and an
/// option's value, `VAR=value` words of `sudo` and `env`, and zsh's `-`,
/// `noglob` and `nocorrect`.
/// Test: `an_option_value_of_a_wrapper_is_not_the_program_14108`.
pub(super) fn strip_wrappers(argv: Vec<Word>) -> Vec<Word> {
    let mut i = 0;
    while let Some(word) = argv.get(i).and_then(Word::lit) {
        // The short options that take the next word as their value.
        let (valued, assigns) = match basename(word) {
            "sudo" => ("CDRTUghprtu", true),
            "env" => ("CPu", true),
            "exec" => ("a", false),
            "time" => ("fo", false),
            "command" | "nohup" | "builtin" | "-" | "noglob" | "nocorrect" => ("", false),
            _ => break,
        };
        i += 1;
        while let Some(arg) = argv.get(i).and_then(Word::lit) {
            if arg.starts_with('-') {
                i += 1 + usize::from(takes_next_word(arg, valued));
            // `=NAME` is a program to zsh, not an assignment.
            } else if assigns && arg.find('=').is_some_and(|at| at > 0) {
                i += 1;
            } else {
                break;
            }
        }
    }
    argv.into_iter().skip(i).collect()
}

/// Whether the wrapper option `arg` has its value in the next word.
fn takes_next_word(arg: &str, valued: &str) -> bool {
    if let Some(long) = arg.strip_prefix("--") {
        return matches!(
            long,
            "unset" | "chdir" | "user" | "group" | "host" | "prompt" | "chroot" | "close-from"
        );
    }
    let short = arg.trim_start_matches('-');
    short
        .find(|c| valued.contains(c))
        .is_some_and(|at| at + 1 == short.len())
}

/// The commands that may run behind a first word this module does not know.
///
/// Why: a wrapper outside [`strip_wrappers`], a word of the shell the grammar
/// takes for a program (`coproc M { tee FILE; }`) and a word computed at run
/// time all run what follows, and how many words stand ahead of the program
/// depends on each of them.
/// What: nothing when `argv` starts with one of [`JUDGED`] or [`NO_RUNNERS`].
/// Else, for each program of [`JUDGED`], the words from its first and from its
/// last place to the end, without braces. The first covers every operand; the
/// last serves when an earlier word only looks like the program. At most two
/// readings per program, so the result stays linear in `argv`.
/// Test: `an_unknown_word_ahead_of_a_program_hides_no_write_14108`,
/// `a_word_of_the_shell_ahead_of_a_program_hides_no_write_14108`,
/// `ordinary_commands_keep_their_verdict_14108`.
pub(super) fn inner_commands(argv: &[Word]) -> Vec<Vec<Word>> {
    let Some((first, rest)) = argv.split_first() else {
        return Vec::new();
    };
    // Not `basename`: `=NAME` counts as unknown.
    let name = first.lit().and_then(|w| w.rsplit('/').next());
    if name.is_some_and(|n| JUDGED.contains(&n) || NO_RUNNERS.contains(&n)) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for program in JUDGED {
        let is_it = |w: &Word| w.lit().map(basename) == Some(program);
        let (Some(start), Some(end)) = (rest.iter().position(is_it), rest.iter().rposition(is_it))
        else {
            continue;
        };
        out.push(without_braces(&rest[start..]));
        if end != start {
            out.push(without_braces(&rest[end..]));
        }
    }
    out
}

/// The script texts the command `argv` runs in a shell; `stdin` holds its
/// here-documents and here-strings.
///
/// Why: a write in a script argument is a write of the call.
/// What: the argument of a shell's `-c`, both the word behind it and the first
/// one that is no option; a shell's stdin when it names no
/// script file; the joined words of `eval`; the action of `trap`. A text the
/// shell computes is not known, so it is not listed.
/// Test: `a_string_the_shell_runs_is_read_14108`,
/// `options_between_dash_c_and_the_script_are_skipped_14108`,
/// `a_trap_action_is_read_in_every_spelling_14108`,
/// `ordinary_commands_keep_their_verdict_14108`.
pub(super) fn scripts(argv: &[Word], stdin: &[String]) -> Vec<String> {
    let Some((program, args)) = argv.split_first() else {
        return Vec::new();
    };
    let args = match args.first().and_then(Word::lit) {
        Some("--") => &args[1..],
        _ => args,
    };
    let known = |w: &Word| w.lit().map(str::to_owned);
    match program.lit() {
        Some("bash" | "sh" | "zsh" | "dash") => match args.iter().position(is_dash_c) {
            Some(at) => {
                let mut places = vec![at + 1, first_operand(args, at)];
                places.dedup();
                places
                    .into_iter()
                    .filter_map(|i| args.get(i).and_then(known))
                    .collect()
            }
            None if reads_stdin(args) => stdin.to_vec(),
            None => Vec::new(),
        },
        Some("eval") => {
            let words: Option<Vec<String>> = args.iter().map(known).collect();
            words
                .filter(|w| !w.is_empty())
                .map(|w| w.join(" "))
                .into_iter()
                .collect()
        }
        // `trap - EXIT` and `trap EXIT` name no action.
        Some("trap") if args.len() > 1 => args
            .first()
            .and_then(known)
            .filter(|action| !is_option(action))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// `-c`, alone or in a cluster such as `-lc`.
fn is_dash_c(word: &Word) -> bool {
    word.lit()
        .is_some_and(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
}

/// Whether the first word of `trap` is `-` or an option, not an action such as
/// zsh's `- PROGRAM`.
fn is_option(word: &str) -> bool {
    word.strip_prefix('-')
        .is_some_and(|flags| flags.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The place of the first operand of a shell in `args`, from the option at
/// `at` on: past every option, and past the name an `o` in a cluster takes.
fn first_operand(args: &[Word], mut at: usize) -> usize {
    while let Some(option) = args.get(at).and_then(Word::lit) {
        if !option.starts_with(['-', '+']) {
            break;
        }
        at += 1;
        if matches!(option, "-" | "--") {
            break;
        }
        if !option.starts_with("--") && option.contains(['o', 'O']) {
            at += 1;
        }
    }
    at
}

/// Whether a shell with the arguments `args` reads its script on stdin: `-s`,
/// or no operand.
fn reads_stdin(args: &[Word]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.lit() {
            Some("/dev/stdin") => return true,
            // `-s`, alone or in a cluster such as `-es`.
            Some(flags)
                if flags.starts_with('-') && !flags.starts_with("--") && flags.contains('s') =>
            {
                return true;
            }
            Some(option) if option.starts_with(['-', '+']) => {
                // `-o NAME`, alone or in a cluster such as `-eo`.
                if !option.starts_with("--") && (option.ends_with('o') || option.ends_with('O')) {
                    args.next();
                }
            }
            _ => return false,
        }
    }
    true
}

fn without_braces(words: &[Word]) -> Vec<Word> {
    words
        .iter()
        .filter(|w| !matches!(w.lit(), Some("{" | "}")))
        .cloned()
        .collect()
}
