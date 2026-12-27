//! Which commands of a script body are SHOWN to end the shared tmux server.
//!
//! Why: #14510 (owner ruling "Block it everywhere"). A finding in a script
//! body refuses the call that runs the script, so this reading must not guess:
//! a script names sockets, folders and pids through variables, and most of
//! those reach a private server. The typed rule may refuse in doubt; here a
//! doubt leaves the finding to the would-refuse log.
//! What: [`shown_kill`] reads a body one simple command at a time. A
//! `kill-server` or a `kill-session -a` counts when [`super::walk`] places it
//! on the fleet's server.
//! It does not count when the command, its script or the caller removed `TMUX`
//! AND set `TMUX_TMPDIR` ([`TmuxEnv`]); an inherited `$TMUX` wins over
//! `TMUX_TMPDIR`, so the second alone excuses nothing. A signal counts for a
//! literal `tmux` name, and for a pid list the script takes from `pgrep`, `ps`
//! or `#{pid}` of the fleet's server. A command in a function, a branch or a
//! `trap` counts, reached or not. A kill of one session never counts ([`Kills`]).
//! Not shown, so log-only: a socket or pid behind a variable, a `tmux`
//! function the script defines, and a program that is not a shell.
//! Test: `tests/tm_hook_tmux_kill_server_14510.rs`,
//! `a_script_kill_is_shown_only_for_the_shared_server_14510`.

use super::super::super::floor_d4::{grammar_prefix, program_positions};
use super::super::super::heredoc::{HeredocBodies, blank_spans};
use super::signal::{
    compound_segments, operand_groups, plain_assignment, refusal, runs_kill, server_words,
    shell_words, substitutions,
};
use super::walk::Walk;
use super::{Kills, ServerEnv, names_whole_server_kill, scratch_server};
use crate::commands::hook_rewrite::is_env_assignment;

/// The most text read behind an assignment for its substitution.
const MAX_VALUE: usize = 4096;

/// One simple command of a script: its words, and its text.
#[derive(Debug, Clone)]
pub(crate) struct ScriptCommand {
    pub(crate) argv: Vec<String>,
    pub(crate) text: String,
}

/// The commands of a body the bash parser cannot read, cut from its text with
/// here-document bodies blanked, so such a body does not pass unread.
/// Test: `a_script_kill_is_shown_only_for_the_shared_server_14510`.
pub(crate) fn commands_from_text(script: &str) -> Vec<ScriptCommand> {
    let scan = HeredocBodies::scan(script);
    let spans: Vec<(usize, usize)> = scan.bodies().iter().map(|b| b.span).collect();
    compound_segments(&blank_spans(script, &spans))
        .into_iter()
        .map(|text| ScriptCommand {
            argv: shell_words(&text),
            text: text.trim().to_string(),
        })
        .collect()
}

/// What a command, a script or a caller did to the variables tmux finds its
/// server through.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TmuxEnv {
    /// `TMUX` is removed or empty.
    cleared: bool,
    /// `TMUX_TMPDIR` names a folder that is not known to be `/tmp`.
    moved: bool,
    /// `env -i`: nothing from outside is left.
    reset: bool,
}

impl TmuxEnv {
    /// The state of a command run with `own` inside this one.
    pub(crate) fn enter(self, own: Self) -> Self {
        if own.reset {
            return own;
        }
        Self {
            cleared: self.cleared || own.cleared,
            moved: self.moved || own.moved,
            reset: self.reset,
        }
    }

    /// Neither the inherited server nor the default one is known to be meant.
    fn private(self) -> bool {
        self.cleared && self.moved
    }

    /// Read one `NAME=value` word.
    fn assign(&mut self, word: &str) {
        if let Some(value) = word.strip_prefix("TMUX=") {
            self.cleared = value.is_empty();
        } else if let Some(value) = word.strip_prefix("TMUX_TMPDIR=") {
            self.moved = is_other_folder(value);
        }
    }

    /// The words in front of a program: assignments, and `env` with its options.
    fn of_words(words: &[String]) -> Self {
        let mut out = Self::default();
        let mut in_env = false;
        let mut words = words.iter();
        while let Some(word) = words.next() {
            match word.as_str() {
                "-i" | "-" | "--ignore-environment" if in_env => {
                    out = Self {
                        cleared: true,
                        moved: false,
                        reset: true,
                    };
                }
                "-u" | "--unset" if in_env => {
                    out.cleared |= words.next().is_some_and(|name| name == "TMUX");
                }
                "-uTMUX" | "--unset=TMUX" if in_env => out.cleared = true,
                other if is_env_assignment(other) => out.assign(other),
                other => in_env |= matches!(other.rsplit('/').next(), Some("env" | "genv")),
            }
        }
        out
    }

    /// What `script` does to its own shell: `unset`, `export` and the like.
    /// Its place in the script is not weighed: a function runs later.
    pub(crate) fn of_shell(script: &str) -> Self {
        let mut out = Self::default();
        if !script.contains("TMUX") {
            return out;
        }
        for segment in compound_segments(script) {
            if !segment.contains("TMUX") {
                continue;
            }
            let words = shell_words(&segment);
            let words = &words[grammar_prefix(&words)..];
            let Some((program, args)) = words.split_first() else {
                continue;
            };
            let mut own = Self::default();
            match program.as_str() {
                "unset" => own.cleared = args.iter().any(|a| a == "TMUX"),
                "export" | "declare" | "typeset" | "local" | "readonly" => {
                    args.iter().for_each(|a| own.assign(a));
                    own.cleared |=
                        args.iter().any(|a| a == "-n") && args.iter().any(|a| a == "TMUX");
                    own.moved |= args.iter().any(|a| a == "TMUX_TMPDIR");
                }
                _ => own.cleared = words == ["TMUX="],
            }
            out = out.enter(own);
        }
        out
    }

    /// The state in which `commands` run the script `word`: what every one of
    /// its calls has in common.
    pub(crate) fn of_call(commands: &[ScriptCommand], word: &str) -> Self {
        commands
            .iter()
            .filter_map(|c| {
                c.argv
                    .iter()
                    .position(|w| w == word)
                    .map(|at| &c.argv[..at])
            })
            .map(Self::of_words)
            .reduce(|a, b| Self {
                cleared: a.cleared && b.cleared,
                moved: a.moved && b.moved,
                reset: a.reset && b.reset,
            })
            .unwrap_or_default()
    }
}

/// Whether a `TMUX_TMPDIR` value is another folder than the default one: not
/// empty, not `/tmp`, not built from the inherited value, no literal `..`.
fn is_other_folder(value: &str) -> bool {
    let value = value.trim_matches(['"', '\'']);
    let folder = value.trim_end_matches('/');
    let climbs = !value.contains(['$', '`']) && value.split('/').any(|part| part == "..");
    !(folder.is_empty()
        || folder == "/tmp"
        || folder == "/private/tmp"
        || value.contains("TMUX_TMPDIR")
        || climbs)
}

/// Why a command of `script` ends the shared server, or `None`.
///
/// What: see the module doc. `script` holds the assignments; `caller` is what
/// the calls that led here did to the environment.
/// Test: `a_script_kill_is_shown_only_for_the_shared_server_14510`.
pub(crate) fn shown_kill(
    script: &str,
    commands: &[ScriptCommand],
    caller: TmuxEnv,
    env: &ServerEnv,
) -> Option<String> {
    let shell = caller.enter(TmuxEnv::of_shell(script));
    let wrapped = defines_tmux(script);
    // A trap's string is read as the commands it holds, each with its own prefix.
    let commands = commands
        .iter()
        .flat_map(|command| match trap_body(&command.argv) {
            Some(body) => commands_from_text(body),
            None => vec![command.clone()],
        });
    commands.into_iter().find_map(|command| {
        let text = &command.text;
        let verb = (!wrapped && names_whole_server_kill(text))
            .then(|| verb_kill(&command, script, shell, env))
            .flatten();
        verb.or_else(|| signal_kill(text, script, shell, env))
    })
}

/// Whether `script` defines a function named `tmux`.
fn defines_tmux(script: &str) -> bool {
    script.lines().map(str::trim_start).any(|line| {
        let line = line.strip_prefix("function ").unwrap_or(line).trim_start();
        line.strip_prefix("tmux")
            .is_some_and(|rest| rest.trim_start().starts_with("()") || rest.trim() == "{")
    })
}

/// The command string of a `trap '<string>' EXIT`.
fn trap_body(argv: &[String]) -> Option<&str> {
    let (program, args) = argv.split_first()?;
    let body = args.iter().find(|a| *a != "--")?;
    (program == "trap" && !body.starts_with('-')).then_some(body.as_str())
}

/// The `kill-server` and `kill-session -a` half of [`shown_kill`].
fn verb_kill(
    command: &ScriptCommand,
    script: &str,
    shell: TmuxEnv,
    env: &ServerEnv,
) -> Option<String> {
    let argv = &command.argv;
    // Neither `TMUX_TMPDIR=$B/tmux` nor the `TMUX` of `env -u TMUX` is a program.
    let at = program_positions(argv)
        .into_iter()
        .find(|(at, program)| program == "tmux" && !is_env_assignment(&argv[*at]))
        .map_or(argv.len(), |(at, _)| at);
    let here = shell.enter(TmuxEnv::of_words(&argv[..at]));
    let options = || {
        let rest = argv.get(at + 1..).unwrap_or_default();
        rest.iter().take_while(|w| !w.starts_with("kill"))
    };
    // `-S` names the socket; `-L` is looked up below `TMUX_TMPDIR`, whatever `TMUX` says.
    let by_label = here.moved && options().any(|w| w.starts_with("-L"));
    if (here.private() || by_label) && !options().any(|w| w.starts_with("-S")) {
        return None;
    }
    Walk::new(script, env, Kills::ServerOnly)
        .judge(&command.text, 0)
        .err()
}

/// The process half of [`shown_kill`] (#10702).
fn signal_kill(text: &str, script: &str, shell: TmuxEnv, env: &ServerEnv) -> Option<String> {
    if !text.contains("kill") {
        return None;
    }
    let words = shell_words(text);
    (0..words.len()).find_map(|i| {
        let program = runs_kill(&words, i).filter(|_| !plain_assignment(&words[i]))?;
        let rest = &words[i + 1..];
        // `kill -0` asks, `kill -l` lists.
        if rest.first().is_some_and(|w| w == "-0" || w == "-l") {
            return None;
        }
        let groups = operand_groups(rest);
        let lists = |body: &str| lists_server_pid(body, shell, env);
        let shown = match program {
            "pkill" => !narrowed(rest) && groups.iter().any(|g| names_server(g, env)),
            "killall" => groups.iter().any(|g| names_server(g, env)),
            _ => {
                groups
                    .iter()
                    .any(|g| pid_sources(g, script).iter().any(|b| lists(b)))
                    || words[..i].iter().any(|w| w == "xargs")
                        && piped_into(text, script).any(lists)
            }
        };
        shown.then(|| refusal(program))
    })
}

/// Whether `pkill`/`pgrep` options limit the match to a parent, group,
/// session or terminal, so the shared server need not be in it.
fn narrowed(words: &[String]) -> bool {
    words.iter().any(|w| {
        [
            "-P",
            "-g",
            "-s",
            "-t",
            "--parent",
            "--pgroup",
            "--session",
            "--terminal",
        ]
        .iter()
        .any(|option| w.starts_with(option))
    })
}

/// Whether the literal process pattern `group` names the shared server.
fn names_server(group: &str, env: &ServerEnv) -> bool {
    let trim = |text: &str| {
        text.trim()
            .trim_matches(['"', '\''])
            .trim_start_matches('^')
            .trim_end_matches('$')
            .to_ascii_lowercase()
    };
    let pattern = trim(group);
    if pattern.contains(['$', '`']) {
        return false;
    }
    pattern.split('|').map(trim).any(|one| {
        let words: Vec<String> = one.split_whitespace().map(str::to_string).collect();
        matches!(
            one.as_str(),
            "tmux" | "tmux:" | "tmux: server" | "tmux server"
        ) || words.first().is_some_and(|w| w == "tmux") && selects_fleet(&one, env) == Some(true)
    })
}

/// Whether the `-L`/`-S` options of the tmux command or pattern in `text`
/// select the fleet's server; `None` when it has none.
fn selects_fleet(text: &str, env: &ServerEnv) -> Option<bool> {
    let server = server_words(text);
    (!server.is_empty()).then(|| scratch_server(&server, env).is_err_and(|miss| miss.fleet))
}

/// Whether `body`, a command that prints pids, prints the shared server's.
fn lists_server_pid(body: &str, shell: TmuxEnv, env: &ServerEnv) -> bool {
    let expands = body
        .split('$')
        .skip(1)
        .any(|rest| rest.starts_with(|c: char| c.is_ascii_alphabetic() || "_{(".contains(c)));
    if expands || body.contains('`') || body.contains("TMUX") {
        return false;
    }
    let by_tmux = body.contains("#{pid}");
    if by_tmux && shell.private() {
        return false;
    }
    let split = |text: &str| -> Vec<String> {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || "_-./".contains(c)))
            .map(|w| w.trim_matches('/').to_ascii_lowercase())
            .filter(|w| !w.is_empty())
            .collect()
    };
    let words = split(body);
    let by_name = words
        .iter()
        .any(|w| matches!(w.rsplit('/').next(), Some("pgrep" | "pidof" | "ps")));
    if !by_tmux && (!by_name || narrowed(&shell_words(body))) {
        return false;
    }
    let names_tmux = |words: &[String]| words.iter().any(|w| w == "tmux");
    let inverts = |words: &[String]| words.iter().any(|w| w == "-v");
    // #14510: `grep tmux | grep -e '-L mine'` keeps only what the second names.
    let narrowed_by_grep = body.split('|').any(|stage| {
        let words = split(stage);
        matches!(
            words.first().map(String::as_str),
            Some("grep" | "egrep" | "fgrep" | "rg")
        ) && !names_tmux(&words)
            && !inverts(&words)
    });
    !narrowed_by_grep
        && body.split('|').any(|stage| {
            let words = split(stage);
            // `grep -v tmux` leaves the server out.
            names_tmux(&words) && !inverts(&words) && selects_fleet(stage, env).unwrap_or(true)
        })
}

/// The substitutions a `kill` operand takes its pids from: its own, or those
/// the script assigns to the variable it names.
fn pid_sources(group: &str, script: &str) -> Vec<String> {
    let own = substitutions(group);
    if !own.is_empty() {
        return own;
    }
    let name = group.trim_matches(['"', '\'', '{', '}', ';']);
    let Some(name) = name.strip_prefix('$').map(|n| n.trim_matches(['{', '}'])) else {
        return Vec::new();
    };
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    if name.is_empty() || !name.chars().all(is_word) {
        return Vec::new();
    }
    [format!("{name}="), format!("for {name} in ")]
        .iter()
        .flat_map(|head| script.match_indices(head).map(|(at, h)| (at, at + h.len())))
        .filter(|&(at, _)| !script[..at].ends_with(|c: char| is_word(c) || "$-{".contains(c)))
        .filter_map(|(_, from)| {
            let value = script[from..].trim_start_matches('"');
            let mut end = value.len().min(MAX_VALUE);
            while !value.is_char_boundary(end) {
                end -= 1;
            }
            let value = &value[..end];
            (value.starts_with("$(") || value.starts_with('`'))
                .then(|| substitutions(value).into_iter().next())
                .flatten()
        })
        .collect()
}

/// The stages in front of `text` on its line, at each place it stands.
fn piped_into<'a>(text: &'a str, script: &'a str) -> impl Iterator<Item = &'a str> {
    script.match_indices(text).map(|(at, _)| {
        let line = script[..at].rsplit('\n').next().unwrap_or("");
        let line = line.rsplit("&&").next().unwrap_or(line);
        let line = line.rsplit("||").next().unwrap_or(line);
        line.rsplit(';').next().unwrap_or(line)
    })
}
