//! The #10665 whole-server tmux kill rule applied to the BODY of a script a
//! Bash command runs.
//!
//! Why: the 2026-11-01 kill ran from line 38 of a scratch script; the Bash
//! command the hook saw was only `bash <script>`. The #8879 script walk
//! (with the #10566 substitution reach) already locates every script a
//! command runs, so this rule reuses it rather than a second walker.
//! What: [`evaluate_script_body_tmux_kill`] locates each script with
//! `walk::each_script`, reads it with `read_script`, and follows the scripts a
//! shell body runs. #14510 (owner ruling "Block it everywhere", 2026-12-27):
//! a body that `kill_server::script::shown_kill` shows to end the SHARED
//! server refuses the call; it was log-only under ruling Dac. A path built
//! from a variable is followed when the last assignment before it is a plain
//! literal ([`with_literal_variables`]): the 2026-12-27 kill ran two scripts
//! down, through `bash $S-mac.sh`.
//! `kill-session -a` counts as such an end.
//! Log-only, so the call runs and the hook records one would-refuse: a kill of
//! one session, a kill the body does not show to be of the shared server, a body in
//! another language that names one, and a script this rule did not judge.
//! Limits: [`MAX_SCRIPT_DEPTH`] scripts deep, [`MAX_SCRIPTS`] scripts in one
//! call, and `MAX_SCRIPT_BYTES` (256 KiB) each. A script past one of them, and
//! one that is missing, unreadable or computed at run time, is recorded.
//! #10706 C2: a trusty-tools `scripts/sandbox_*.sh` whose bytes match `HEAD`
//! is trusted unread (`trusted_sandbox_script`).
//! Test: `a_kill_server_in_a_script_body_is_refused`,
//! `a_scratch_socket_kill_in_a_script_is_allowed`,
//! `a_literal_variable_is_read_into_a_script_path_14510`,
//! `sandbox_daemon_script_allowed_by_repo_and_content`,
//! `tests/tm_hook_tmux_kill_server_14510.rs`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use super::operand::plain_literal;
use super::parse::script_units_naming;
use super::walk::each_script;
use super::{
    Body, Family, MAX_SCRIPT_DEPTH, Unread, family_of, read_script, shebang_interpreter,
    without_comment_lines,
};
use crate::commands::pm_guard_bash::kill_server::script::{
    ScriptCommand, TmuxEnv, commands_from_text, shown_kill,
};
use crate::commands::pm_guard_bash::kill_server::{
    KillVerdict, Kills, ServerEnv, evaluate_kills, names_whole_server_kill, refusal,
};
use crate::commands::pm_guard_secret_script_self::{ToplevelRisk, resolve_self_paths_with};

/// #14510: the most scripts one call's walk reads.
const MAX_SCRIPTS: usize = 32;

/// #14510: the most text [`with_literal_variables`] writes for one body.
const MAX_EXPANDED: usize = 1024 * 1024;

/// #14510: the longest value [`with_literal_variables`] keeps.
const MAX_LITERAL: usize = 4096;

/// The verdict on the scripts a Bash command runs: a refusal for a body that
/// is shown to end the shared tmux server, a would-refuse for any other
/// finding of `kills`, or `None`.
pub(crate) fn evaluate_script_body_tmux_kill(
    command: &str,
    cwd: &Path,
    env: &ServerEnv,
    kills: Kills,
) -> Option<KillVerdict> {
    let mut walk = ScriptWalk {
        env,
        kills,
        seen: Vec::new(),
        soft: None,
    };
    walk.scripts_of(command, &[cwd.to_path_buf()], TmuxEnv::default(), 0)
        .map(KillVerdict::Refuse)
        .or(walk.soft.map(KillVerdict::LogOnly))
}

/// One call's walk over the scripts it runs.
struct ScriptWalk<'a> {
    env: &'a ServerEnv,
    kills: Kills,
    /// The scripts read, each with the environment it was judged in.
    seen: Vec<(PathBuf, TmuxEnv)>,
    /// The first log-only finding.
    soft: Option<String>,
}

impl ScriptWalk<'_> {
    /// Keep the first log-only finding; the walk goes on.
    fn note(&mut self, why: String) {
        self.soft.get_or_insert(why);
    }

    /// Record a script this rule did not judge (#14510).
    fn unjudged(&mut self, word: &str, why: &str) {
        self.note(format!(
            "the tmux kill rule (#14510) did not judge the script `{word}`: {why}. The call runs"
        ));
    }

    /// Judge each script `text` runs, in the environment `shell`.
    fn scripts_of(
        &mut self,
        text: &str,
        bases: &[PathBuf],
        shell: TmuxEnv,
        depth: usize,
    ) -> Option<String> {
        // #14510: `S=/a/part3` … `bash $S-mac.sh`.
        let text = with_literal_variables(text);
        // #14510: a caller that removed `TMUX` runs its scripts without it.
        let commands = if text.contains("TMUX") {
            commands_of(&text)
        } else {
            Vec::new()
        };
        let shell = shell.enter(TmuxEnv::of_shell(&text));
        each_script(&text, bases, |word, found, interpreter, seg_bases| {
            let path = match found {
                Ok(path) => path,
                Err(why) => {
                    self.unjudged(word, unread_cause(why));
                    return None;
                }
            };
            let caller = shell.enter(TmuxEnv::of_call(&commands, word));
            self.script(word, &path, interpreter, seg_bases, caller, depth)
        })
    }

    /// Judge one script body, then the scripts a shell body runs.
    fn script(
        &mut self,
        word: &str,
        path: &Path,
        interpreter: Option<&str>,
        bases: &[PathBuf],
        caller: TmuxEnv,
        depth: usize,
    ) -> Option<String> {
        // #13887: a disk read, off the text clock.
        let key = crate::commands::pm_guard_text_clock::outside(|| std::fs::canonicalize(path))
            .unwrap_or_else(|_| path.to_path_buf());
        let key = (key, caller);
        if self.seen.contains(&key) {
            return None;
        }
        if self.seen.len() >= MAX_SCRIPTS {
            self.unjudged(word, "the call runs more than 32 scripts");
            return None;
        }
        let body = match read_script(path) {
            Ok(Body::Script(body)) => body,
            Ok(Body::Executable) => return None,
            Err(why) => {
                self.unjudged(word, unread_cause(why));
                return None;
            }
        };
        if trusted_sandbox_script(&key.0, &body) {
            return None;
        }
        // Not marked as seen: a shorter way to the same script is still judged.
        if depth >= MAX_SCRIPT_DEPTH {
            self.unjudged(word, unread_cause(Unread::TooDeep));
            return None;
        }
        self.seen.push(key);
        let interpreter = interpreter
            .map(str::to_string)
            .unwrap_or_else(|| shebang_interpreter(&body));
        if family_of(&interpreter) != Some(Family::Shell) {
            if names_whole_server_kill(&body) {
                self.note(refusal(&format!(
                    "the script `{word}` names one, and the guard cannot read it as shell"
                )));
            }
            return None;
        }
        let text = without_comment_lines(&body);
        // #14510: only what the body shows refuses; the call dies with the server.
        if text.contains("kill")
            && let Some(why) = shown_kill(&text, &commands_of(&text), caller, self.env)
        {
            return Some(format!(
                "{} Found in the script `{word}` this command runs, reached or not. \
                 `[pm_guard] enabled = false` does not turn this rule off.",
                refusal(&why)
            ));
        }
        if let Some(KillVerdict::Refuse(why) | KillVerdict::LogOnly(why)) =
            evaluate_kills(&text, self.env, self.kills)
        {
            self.note(format!("{why} Found in the script `{word}`."));
        }
        let risk = ToplevelRisk::scan(&body, false, interpreter.contains("zsh"));
        let nested = resolve_self_paths_with(&body, path, risk);
        self.scripts_of(&nested, bases, caller, depth + 1)
    }
}

/// The simple commands of `text`; one the bash parser cannot read is cut from
/// its text instead, so it is judged all the same (#14510).
fn commands_of(text: &str) -> Vec<ScriptCommand> {
    match script_units_naming(text) {
        Ok(units) => units
            .into_iter()
            .map(|unit| ScriptCommand {
                argv: unit.argv,
                text: unit.text,
            })
            .collect(),
        Err(_) => commands_from_text(text),
    }
}

/// Why a script was not judged, as the record says it.
fn unread_cause(why: Unread) -> &'static str {
    match why {
        Unread::Unreadable => "it cannot be read",
        Unread::NotRegular => "it is not a regular file",
        Unread::TooDeep => "it is nested more than 4 scripts deep",
        Unread::SubstitutionTooDeep => "it runs in substitutions nested too deep",
        Unread::TooLarge => "it is larger than 256 KiB",
        Unread::NotText => "it is not UTF-8 text",
        Unread::Missing => "it does not exist",
        Unread::Unresolvable => "its path is computed at run time",
        Unread::Unplaceable | Unread::Unparsed | Unread::ComputedCommand => {
            "the command that runs it cannot be parsed"
        }
    }
}

/// `text` with each `$NAME` and `${NAME}` replaced by the plain literal its
/// last assignment before that place gives it, and `$HOME` by the home folder.
///
/// Why: #14510: the script that killed the server was run as `bash $S-mac.sh`.
/// What: used only to find scripts on disk, so quoting is not weighed: a
/// replacement too many can only name one more file, and a file that does not
/// exist is not judged. A value that is no [`plain_literal`] forgets the name.
/// Text that would grow past [`MAX_EXPANDED`] is returned as it was.
/// Test: `a_literal_variable_is_read_into_a_script_path_14510`.
fn with_literal_variables(text: &str) -> String {
    if !text.contains('$') {
        return text.to_string();
    }
    crate::commands::pm_guard_work_budget::spend(text.len());
    let mut known: HashMap<String, String> = HashMap::new();
    if let Some(home) = dirs::home_dir().map(|h| h.display().to_string())
        && plain_literal(&home)
    {
        known.insert("HOME".to_string(), home);
    }
    let mut out = String::with_capacity(text.len());
    let (mut at, mut word_start) = (0, true);
    while let Some(c) = text[at..].chars().next() {
        if out.len() > MAX_EXPANDED {
            return text.to_string();
        }
        let rest = &text[at..];
        if word_start && let Some((name, value)) = assignment(rest) {
            at += name.len() + 1 + value.len();
            let value = replaced(value, &known);
            out.push_str(name);
            out.push('=');
            out.push_str(&value);
            let bare = value.trim_matches(['"', '\'']);
            if plain_literal(bare) && bare.len() <= MAX_LITERAL {
                known.insert(name.to_string(), bare.to_string());
            } else {
                known.remove(name);
            }
            word_start = false;
            continue;
        }
        if c == '$'
            && !text[..at].ends_with('\\')
            && let Some((name, len)) = variable(rest)
            && let Some(value) = known.get(name)
        {
            out.push_str(value);
            at += len;
            word_start = false;
            continue;
        }
        out.push(c);
        at += c.len_utf8();
        word_start = c.is_whitespace() || ";&|({".contains(c);
    }
    out
}

/// `value` with the variables in `known` replaced.
fn replaced(value: &str, known: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(value.len());
    let mut at = 0;
    while let Some(c) = value[at..].chars().next() {
        if out.len() > MAX_EXPANDED {
            return value.to_string();
        }
        match variable(&value[at..]).and_then(|(name, len)| Some((known.get(name)?, len))) {
            Some((found, len)) => {
                out.push_str(found);
                at += len;
            }
            None => {
                out.push(c);
                at += c.len_utf8();
            }
        }
    }
    out
}

/// The leading shell name of `text`, which may be empty.
fn leading_name(text: &str) -> &str {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let name = &text[..text.find(|c| !is_word(c)).unwrap_or(text.len())];
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        ""
    } else {
        name
    }
}

/// The name and length of the `$NAME` or `${NAME}` that opens `text`.
fn variable(text: &str) -> Option<(&str, usize)> {
    let rest = text.strip_prefix('$')?;
    let (name, len) = match rest.strip_prefix('{') {
        Some(braced) => {
            let name = leading_name(braced);
            braced[name.len()..].strip_prefix('}')?;
            (name, name.len() + 3)
        }
        None => {
            let name = leading_name(rest);
            (name, name.len() + 1)
        }
    };
    (!name.is_empty()).then_some((name, len))
}

/// The name and raw value of the `NAME=value` that opens `text`: one quoted
/// string, or the text up to a blank or an operator.
fn assignment(text: &str) -> Option<(&str, &str)> {
    let name = leading_name(text);
    let value = text[name.len()..].strip_prefix('=')?;
    if name.is_empty() {
        return None;
    }
    let quoted = value
        .chars()
        .next()
        .filter(|c| matches!(c, '"' | '\''))
        .and_then(|quote| value[1..].find(quote).map(|end| end + 2));
    let from = quoted.unwrap_or(0);
    let end = value[from..]
        .find(|c: char| c.is_whitespace() || ";&|)".contains(c))
        .map_or(value.len(), |end| from + end);
    Some((name, &value[..end]))
}

/// Whether `path` is a trusty-tools sandbox launcher the guard trusts unread.
///
/// Why: #10706 C2 (Architect direction). The sandbox scripts stop their own
/// server with `env -i PATH="$PATH" tmux -S "$SOCK" kill-server`, and with
/// the `env -i` fallback gone the floor cannot resolve `$SOCK`. They are
/// trusted by where they live and by their bytes instead.
/// What: `true` when `path` (canonical) is `<root>/scripts/sandbox_*.sh`,
/// `<root>` is the top of a git work tree whose `origin` is
/// bobmatnyc/trusty-tools, and `body` hashes to the blob `HEAD` holds at that
/// path — an uncommitted edit, or a copy in another repo, is judged as usual.
/// Test: `sandbox_daemon_script_allowed_by_repo_and_content`.
fn trusted_sandbox_script(path: &Path, body: &str) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let scripts = path
        .parent()
        .filter(|d| d.file_name() == Some("scripts".as_ref()));
    let Some(root) = scripts.and_then(Path::parent) else {
        return false;
    };
    if !(name.starts_with("sandbox_") && name.ends_with(".sh")) {
        return false;
    }
    let head = format!("HEAD:scripts/{name}");
    let Some(out) = git(root, &["rev-parse", "--show-toplevel", &head], None) else {
        return false;
    };
    let mut lines = out.lines();
    let (Some(top), Some(blob)) = (lines.next(), lines.next()) else {
        return false;
    };
    // Both sides canonical: a symlinked workspace path must still match.
    // #13887: disk reads, off the text clock.
    let at_top = crate::commands::pm_guard_text_clock::outside(|| {
        std::fs::canonicalize(top)
            .ok()
            .zip(std::fs::canonicalize(root).ok())
            .is_some_and(|(t, r)| t == r)
    });
    let origin = git(root, &["config", "--get", "remote.origin.url"], None);
    let ours = origin.is_some_and(|url| {
        let url = url.trim().trim_end_matches('/').to_ascii_lowercase();
        let url = url.strip_suffix(".git").unwrap_or(&url);
        url.ends_with("github.com/bobmatnyc/trusty-tools")
            || url.ends_with("github.com:bobmatnyc/trusty-tools")
    });
    let hashed = || {
        git(
            root,
            &["hash-object", "--no-filters", "--stdin"],
            Some(body),
        )
    };
    at_top && ours && hashed().is_some_and(|h| h.trim() == blob.trim())
}

/// `git -C <dir> <args>` with `input` on stdin: its stdout, or `None` when it
/// fails. The hook's `GIT_DIR`-family variables are dropped so `-C` decides.
fn git(dir: &Path, args: &[&str], input: Option<&str>) -> Option<String> {
    // #13887: a process read, off the text clock.
    crate::commands::pm_guard_text_clock::outside(|| git_run(dir, args, input))
}

/// [`git`], running the process.
fn git_run(dir: &Path, args: &[&str], input: Option<&str>) -> Option<String> {
    use std::io::Write;
    use std::process::Stdio;
    let mut child = trusty_common::git::command_in(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Reap the child before acting on a failed write, so it never lingers.
    let wrote = match (input, child.stdin.take()) {
        (Some(input), Some(mut stdin)) => stdin.write_all(input.as_bytes()).is_ok(),
        (Some(_), None) => false,
        (None, _) => true,
    };
    let out = child.wait_with_output().ok()?;
    wrote.then_some(())?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).ok())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> ServerEnv {
        ServerEnv {
            tmux: Some("/tmp/tmux-501/default,4242,0".into()),
            tmux_tmpdir: None,
            uid: 501,
        }
    }

    #[test]
    fn a_kill_server_in_a_script_body_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let t = dir.path().display().to_string();
        let script = dir.path().join("exp2.sh");
        let body = format!("#!/bin/bash\nset -e\nT={t}\nTMUX_TMPDIR=\"$T\" tmux kill-server\n");
        std::fs::write(&script, body).expect("write script");
        let inner = dir.path().join("outer.sh");
        std::fs::write(&inner, format!("bash {}\n", script.display())).expect("write outer");
        let python = dir.path().join("k.py");
        std::fs::write(&python, "import os\nos.system('tmux kill-server')\n").expect("write py");
        for command in [
            format!("bash {}", script.display()),
            "bash exp2.sh".to_string(),
            format!("X=$(sh {})", script.display()),
            format!("bash {}", inner.display()),
            format!("python3 {}", python.display()),
        ] {
            let found = evaluate_script_body_tmux_kill(&command, dir.path(), &env(), Kills::All);
            // #14510: a shell body refuses; a Python body is log-only.
            let why = match found {
                Some(KillVerdict::Refuse(why)) if !command.starts_with("python3") => why,
                Some(KillVerdict::LogOnly(why)) if command.starts_with("python3") => why,
                other => panic!("{command}: {other:?}"),
            };
            assert!(why.contains("#10665"), "{command}: {why}");
        }
    }

    #[test]
    fn a_scratch_socket_kill_in_a_script_is_allowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("clean.sh");
        let sock = dir.path().join("s.sock");
        let sock = sock.display();
        // #10665 r2: the standing rule's `env -u TMUX` form, in a body too.
        for body in [
            format!("tmux -S {sock} kill-server\necho done\n"),
            format!("env -u TMUX tmux -S {sock} kill-server\n"),
            format!("env --unset=TMUX tmux -S {sock} kill-server\n"),
        ] {
            std::fs::write(&script, &body).expect("write script");
            let command = format!("bash {}", script.display());
            assert_eq!(
                evaluate_script_body_tmux_kill(&command, dir.path(), &env(), Kills::All),
                None,
                "{body}"
            );
        }
    }

    /// #14510: a script path is read through the last plain literal before it.
    #[test]
    fn a_literal_variable_is_read_into_a_script_path_14510() {
        for (text, wanted) in [
            ("S=/a/part3\nbash $S-mac.sh", "bash /a/part3-mac.sh"),
            ("S='/a/p'; bash \"${S}\"/x.sh", "bash \"/a/p\"/x.sh"),
            ("A=/a\nexport B=$A/b\nbash $B/x.sh", "bash /a/b/x.sh"),
            ("S=/a; bash $S.sh; S=/b; bash $S.sh", "bash /b.sh"),
            ("S=/a\nS=$(pwd)\nbash $S/x.sh", "bash $S/x.sh"),
            ("bash $S/x.sh; S=/a", "bash $S/x.sh"),
            ("S=/a\nbash \\$S ${S%/} $SX", "bash \\$S ${S%/} $SX"),
        ] {
            let found = with_literal_variables(text);
            assert!(found.contains(wanted), "{text:?} gave {found:?}");
        }
        // A value used many times does not grow the text without bound.
        let big = format!("S={}\n{}", "a".repeat(4_000), "$S ".repeat(10_000));
        assert_eq!(with_literal_variables(&big), big);
    }
}
