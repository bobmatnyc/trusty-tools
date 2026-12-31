//! Rule dispatch, rule 1 (trust-anchor writes) and rule 5 (production
//! deletes) for the minimal pm-guard (#11431).
//!
//! Why: each rule decides on a structured fact — a canonical path or a
//! parsed argv — never on words in the command text (brief §2).
//! What: one `PreToolUse` payload becomes facts, judged by rule 1
//! ([`r1_decide`]) and then by the observe-only rules ([`observed`]).
//! Rules 2 and 3 live in [`super::rules_git`].
//! Test: `rules_tests.rs`, the replay in `replay_tests.rs`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::binding::Binding;
use super::facts::{Cmd, Facts, parse_bash};
use super::paths::{canon, is_trust_anchor, is_trusty_launch_job, resolve};
use super::rules_git::{r2_destructive, r3_cross_repo};
use super::unread::names_anchor;

/// What a rule evaluation may read besides the payload.
#[derive(Debug, Clone)]
pub(crate) struct GuardEnv {
    pub home: PathBuf,
    /// `CLAUDE_PROJECT_DIR`: the session's repository.
    pub project_dir: Option<PathBuf>,
    /// The payload `cwd`, or the process cwd.
    pub cwd: PathBuf,
    /// Rule 5 allow list for this session: argv prefixes (`gh api -X DELETE repos/a/b`).
    pub r5_allow: Vec<String>,
    /// The Architect runs rule 1 only (brief §2).
    pub architect: bool,
    /// #12420: the process-bound Architect check that clears a trusty job
    /// plist hit; never the stamp in `architect`.
    pub binding: Binding,
}

/// One would-refuse.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Hit {
    pub rule: &'static str,
    pub fact: Value,
}

/// The first would-refuse for one tool call, and how many commands were unparsed.
///
/// Why: see the module doc.
/// What: Write/Edit/MultiEdit/NotebookEdit → rule 1 on the target path.
/// Bash → rule 1 on every write target, then (PM profile) rule 2 on every
/// command, rules 3 and 5 on parsed commands only. Other tools → nothing.
/// Test: `r1_flags_writes_to_each_anchor`, `r5_flags_delete_verbs_unless_allowed`.
#[cfg(test)]
pub(crate) fn evaluate(tool: &str, input: &Value, env: &GuardEnv) -> (Option<Hit>, usize) {
    let (r1, facts) = match r1_decide(tool, input, env) {
        Ok(decided) => decided,
        Err(error) => {
            let fact = json!({ "error": error });
            return (Some(Hit { rule: "R1", fact }), 0);
        }
    };
    let unparsed = facts.as_ref().map_or(0, |f| f.unparsed);
    let hit = r1.or_else(|| facts.as_ref().and_then(|f| observed(f, env)));
    (hit, unparsed)
}

/// Rule 1 alone, and the parsed Bash facts the observe-only rules reuse.
///
/// Why (#10690, owner ruling D0u): rule 1 enforces in every mode while
/// rules 2, 3 and 5 only record, so the caller must be able to tell a
/// rule-1 decision that completed from one that did not.
/// What: the rule-1 [`Hit`] for an edit tool's target or any Bash write
/// target, plus the Bash [`Facts`] (`None` for other tools). `Err` names
/// why rule 1 could not judge: `no_target` (an edit tool with no string
/// path), `bash_unjudged` (the parse dropped part of the command),
/// `bash_unparsed` (#14108: the parse reported an error, found no write, and
/// the command names an anchor).
/// Test: `r1_flags_writes_to_each_anchor`, `an_unreadable_project_settings_file_is_an_r1_hit`,
/// `a_command_the_grammar_cannot_read_is_refused_beside_an_anchor_14108`,
/// `a_dropped_bash_parse_refuses`, `an_edit_with_no_target_refuses`.
pub(crate) fn r1_decide(
    tool: &str,
    input: &Value,
    env: &GuardEnv,
) -> Result<(Option<Hit>, Option<Facts>), &'static str> {
    match tool {
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => Ok((r1_tool_write(input, env)?, None)),
        "Bash" => {
            let command = input["command"].as_str().unwrap_or("");
            let facts = parse_bash(command, &env.cwd, &env.home);
            // #10690: commands the parse never walked may write an anchor.
            if facts.dropped {
                return Err("bash_unjudged");
            }
            // #12419: a redirect carries its content; a command's is read on demand.
            let r1 = facts
                .redirects
                .iter()
                .filter_map(|r| {
                    let content = r.content.as_deref().map(Written::Known);
                    r.target.lit().map(|t| (t, &r.cwd, None, content))
                })
                .chain(facts.cmds.iter().flat_map(|c| {
                    write_targets(c)
                        .into_iter()
                        .map(move |t| (t, &c.cwd, Some(c), Some(Written::CopyOf(c))))
                }))
                .find_map(|(t, cwd, cmd, written)| {
                    r1_bash_target(&resolve(cwd, t), env, cmd, written)
                })
                // #12419 fix round (#8439): plutil rewriting any plist in place.
                .or_else(|| facts.cmds.iter().find_map(r1_plutil_in_place));
            // #14108: beside a parse error "no write found" is no answer.
            if r1.is_none() && facts.broken && names_anchor(command, &facts, &env.cwd, &env.home) {
                return Err("bash_unparsed");
            }
            Ok((r1, Some(facts)))
        }
        _ => Ok((None, None)),
    }
}

/// The first observe-only hit (rules 2, 3, 5) in parsed Bash facts.
///
/// What: none for the Architect (rule 1 only); rule 2 on every command,
/// rules 3 and 5 on parsed commands only.
/// Test: `r5_flags_delete_verbs_unless_allowed`.
pub(crate) fn observed(facts: &Facts, env: &GuardEnv) -> Option<Hit> {
    if env.architect {
        return None;
    }
    facts.cmds.iter().find_map(|c| {
        r2_destructive(c, env).or_else(|| {
            (!c.unparsed)
                .then(|| r3_cross_repo(c, env).or_else(|| r5_delete(c, env)))
                .flatten()
        })
    })
}

fn r1_tool_write(input: &Value, env: &GuardEnv) -> Result<Option<Hit>, &'static str> {
    // #10690: an edit with no target path cannot be judged; refuse it.
    let path = input["file_path"]
        .as_str()
        .or_else(|| input["notebook_path"].as_str())
        .ok_or("no_target")?;
    let real = canon(&resolve(&env.cwd, path));
    // Decide on the canonical path first; only a project-tier settings file is read.
    if is_trust_anchor(&real, &env.home, true) {
        return Ok(r1_path(&real, env, true, None));
    }
    if !is_trust_anchor(&real, &env.home, false) {
        return Ok(None);
    }
    // A project-tier settings write is a rule-1 fact only when it touches a guard entry.
    let touches = touches_guard(&real, Some(&input.to_string()));
    Ok(r1_path(&real, env, !touches, None))
}

/// What a Bash write puts in its target (#12419).
#[derive(Clone, Copy)]
enum Written<'a> {
    /// Bytes the command text fixes: a heredoc body or an `echo` literal.
    Known(&'a str),
    /// A command's write: a `cp`/`mv`/`install` source file, read on demand.
    CopyOf(&'a Cmd),
}

/// Rule 1 on one Bash write target.
///
/// Why (#12419): a Bash write to a project `.claude/settings*.json` was always
/// a hit, though an Edit of the same file is judged by its content.
/// What: an anchor for every writer is a hit. A project-tier settings file is
/// a hit when [`touches_guard`] says so; the content is a redirect's known
/// bytes, or a copy's single literal source file. No knowable content (`None`)
/// is a hit: fail closed.
/// Test: `a_bash_write_of_known_plain_content_to_project_settings_is_allowed_12419`,
/// `a_bash_write_to_project_settings_still_refuses_12419`.
fn r1_bash_target(
    path: &Path,
    env: &GuardEnv,
    cmd: Option<&Cmd>,
    written: Option<Written>,
) -> Option<Hit> {
    let real = canon(path);
    if is_trust_anchor(&real, &env.home, true) {
        return r1_path(&real, env, true, cmd);
    }
    if !is_trust_anchor(&real, &env.home, false) {
        return None;
    }
    let content = match written {
        Some(Written::Known(text)) => Some(text.to_owned()),
        Some(Written::CopyOf(cmd)) => copy_source(cmd),
        None => None,
    };
    let touches = touches_guard(&real, content.as_deref());
    r1_path(&real, env, !touches, cmd)
}

/// Whether a project settings write touches a guard entry: the file on disk
/// names `--pm-guard`, or cannot be read (#10690), or `written` names it, or
/// `written` is not knowable (#12419).
fn touches_guard(real: &Path, written: Option<&str>) -> bool {
    // #10690: a file that exists but cannot be read may hold a guard entry; refuse.
    let existing = match std::fs::read_to_string(real) {
        Ok(text) => text.contains("--pm-guard"),
        Err(e) => e.kind() != std::io::ErrorKind::NotFound,
    };
    existing || written.is_none_or(|w| w.contains("--pm-guard"))
}

/// The text a `cp`, `mv` or `install` puts in its destination: its one
/// literal source, read when it is a regular file (#12419).
fn copy_source(cmd: &Cmd) -> Option<String> {
    if !matches!(cmd.name(), "cp" | "mv" | "install") {
        return None;
    }
    let mut pos = Vec::new();
    for word in cmd.argv.iter().skip(1) {
        let word = word.lit()?;
        if word.starts_with("-t") || word.starts_with("--target") {
            return None;
        }
        if !word.starts_with('-') {
            pos.push(word);
        }
    }
    let [source, _dest] = pos.as_slice() else {
        return None;
    };
    let source = resolve(&cmd.cwd, source);
    std::fs::metadata(&source)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    std::fs::read_to_string(source).ok()
}

/// The rule-1 [`Hit`] for a write to canonical `path`, or `None`.
///
/// What: no hit off the anchor list. #12420 (owner decision on #12309): a
/// trusty launchd job plist is cleared for the bound Architect's main thread
/// ([`Binding::check`]); any other caller, or a check that fails or errors,
/// keeps the hit, and the fact records the failed check as `architect_binding`.
/// Test: `the_bound_architect_may_write_a_trusty_launch_agent_12420`,
/// `a_trusty_launch_agent_stays_refused_for_every_other_caller_12420`,
/// `a_binding_error_keeps_the_trusty_launch_agent_refused_12420`.
fn r1_path(path: &Path, env: &GuardEnv, no_guard_entry: bool, cmd: Option<&Cmd>) -> Option<Hit> {
    let real = canon(path);
    if !is_trust_anchor(&real, &env.home, no_guard_entry) {
        return None;
    }
    let mut fact = cmd.map_or_else(|| json!({}), argv_fact);
    // #12420: only the bound Architect's main thread clears a trusty job plist.
    if is_trusty_launch_job(&real, &env.home) {
        match env.binding.check() {
            Ok(()) => return None,
            Err(why) => fact["architect_binding"] = json!(why),
        }
    }
    fact["target"] = json!(real.display().to_string());
    Some(Hit { rule: "R1", fact })
}

/// The files a command writes, read from its argv.
///
/// Why: rule 1 must see `cp x ~/.cargo/bin/tm` and the #8439 in-place
/// `plutil -extract`, not only `>` redirects.
/// What: `tee` args; the last arg of `cp`/`mv`/`install`/`ln`; `rm`,
/// `unlink`, `truncate`, `shred` args; `sed -i`/`perl -i` args; `plutil`'s
/// last arg for an editing verb with no `-o`, or its `-o <file>`; `dd of=`.
/// Test: `r1_flags_writes_to_each_anchor`.
pub(crate) fn write_targets(cmd: &Cmd) -> Vec<&str> {
    let args = cmd.lit_args();
    let pos: Vec<&str> = args
        .iter()
        .copied()
        .filter(|a| !a.starts_with('-'))
        .collect();
    let has = |f: &str| args.iter().any(|a| a.starts_with(f));
    match cmd.name() {
        "tee" | "rm" | "unlink" | "truncate" | "shred" => pos,
        "cp" | "mv" | "install" | "ln" if pos.len() >= 2 => {
            pos.last().copied().into_iter().collect()
        }
        "sed" if has("-i") || has("--in-place") => pos,
        "perl"
            if args
                .iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('i')) =>
        {
            pos
        }
        "plutil" => {
            let edits = PLUTIL_EDITS.iter().any(|v| args.contains(v));
            // `-o <file>` writes <file>; `-o -` writes stdout; no `-o` writes the input.
            match args.iter().position(|a| *a == "-o") {
                Some(i) => args
                    .get(i + 1)
                    .filter(|o| **o != "-")
                    .copied()
                    .into_iter()
                    .collect(),
                None if edits => pos.last().copied().into_iter().collect(),
                None => Vec::new(),
            }
        }
        "dd" => args.iter().filter_map(|a| a.strip_prefix("of=")).collect(),
        _ => Vec::new(),
    }
}

/// The plutil verbs that write a plist: in place unless `-o` names an output.
const PLUTIL_EDITS: [&str; 5] = ["-extract", "-convert", "-insert", "-replace", "-remove"];

/// Rule 1 on plutil rewriting a plist in place (#12419 fix round, #8439).
///
/// Why: `plutil -extract <key> <fmt> <file>` with no `-o` writes the value back
/// over its input; it truncated live third-party launchd jobs (#8439). The
/// #12419 narrowing took those plists out of the anchor list, so this form is
/// refused on its own, for every plist and every role (#8439).
/// What: a hit when `plutil` runs an editing verb ([`PLUTIL_EDITS`]) with no
/// `-o` and no `-e` (a `-convert` to a new extension), and its last literal
/// positional word ends in `.plist`, in any case. `-o <file>`, `-o -`, `-p`
/// and `-lint` pass; a `-o <file>` output is judged by [`write_targets`].
/// Test: `plutil_rewriting_any_plist_in_place_is_refused_12419`,
/// `r1_flags_writes_to_each_anchor`.
fn r1_plutil_in_place(cmd: &Cmd) -> Option<Hit> {
    if cmd.name() != "plutil" {
        return None;
    }
    let args = cmd.lit_args();
    let edits = PLUTIL_EDITS.iter().any(|v| args.contains(v));
    if !edits || args.contains(&"-o") || args.contains(&"-e") {
        return None;
    }
    let target = args.iter().rev().find(|a| !a.starts_with('-'))?;
    target.to_ascii_lowercase().ends_with(".plist").then(|| {
        let mut fact = argv_fact(cmd);
        fact["target"] = json!(canon(&resolve(&cmd.cwd, target)).display().to_string());
        fact["in_place"] = json!("plutil");
        Hit { rule: "R1", fact }
    })
}

/// Rule 5: a production-delete verb not on this session's allow list.
///
/// Why: a remote delete cannot be undone from the session (#8875).
/// What: `gh api` with method DELETE, `gh repo delete`, `aws` `delete*` /
/// `terminate*` / `s3 rb|rm`, `vercel|vc rm|remove`, `fly|flyctl destroy`,
/// `heroku apps:destroy`, `kubectl delete`, `terraform destroy`, `gcloud ...
/// delete`. An allow-list entry is an argv prefix.
/// Test: `r5_flags_delete_verbs_unless_allowed`.
pub(crate) fn r5_delete(cmd: &Cmd, env: &GuardEnv) -> Option<Hit> {
    let args = cmd.lit_args();
    let pos: Vec<&str> = args
        .iter()
        .copied()
        .filter(|a| !a.starts_with('-'))
        .collect();
    let first = pos.first().copied().unwrap_or("");
    let hit = match cmd.name() {
        "gh" if first == "api" => args.iter().enumerate().any(|(i, a)| {
            let method = match *a {
                "-X" | "--method" => args.get(i + 1).copied().unwrap_or(""),
                other => other
                    .strip_prefix("--method=")
                    .or_else(|| other.strip_prefix("-X"))
                    .unwrap_or(""),
            };
            method.eq_ignore_ascii_case("delete")
        }),
        "gh" => first == "repo" && pos.get(1) == Some(&"delete"),
        "aws" => pos.get(1).is_some_and(|op| {
            op.starts_with("delete")
                || op.starts_with("terminate")
                || (first == "s3" && matches!(*op, "rb" | "rm"))
        }),
        "vercel" | "vc" => matches!(first, "rm" | "remove"),
        "fly" | "flyctl" => pos.contains(&"destroy"),
        "heroku" => pos.iter().any(|p| p.ends_with("destroy")),
        "kubectl" => first == "delete",
        "terraform" | "tofu" => first == "destroy",
        "gcloud" => pos.contains(&"delete"),
        _ => false,
    };
    if !hit {
        return None;
    }
    let spelled = std::iter::once(cmd.name())
        .chain(args.iter().copied())
        .collect::<Vec<_>>()
        .join(" ");
    if env
        .r5_allow
        .iter()
        .any(|a| !a.is_empty() && spelled.starts_with(a.as_str()))
    {
        return None;
    }
    Some(Hit {
        rule: "R5",
        fact: argv_fact(cmd),
    })
}

/// The logged fact for a command; never an argument value.
///
/// Why: an argument can carry a credential (`https://u:tok@host/..`,
/// `--token=X`, `-H "Authorization: .."`), and the log must hold none
/// (#11431 review).
/// What: `argv0`; `subcommand`, the first bare lowercase word among the
/// first two positionals (`push`, `api`, `delete`); flag NAMES only, long
/// flags cut at `=` and short flags at two characters (`-XDELETE` → `-X`);
/// and the count of positional words. Rules add their own derived facts
/// (`target`, `branch`, repo slugs).
/// Test: `the_log_holds_no_argument_values`.
pub(crate) fn argv_fact(cmd: &Cmd) -> Value {
    let mut flags = Vec::new();
    let mut positional = Vec::new();
    for word in cmd.argv.iter().skip(1) {
        match word.lit() {
            Some(f) if f.starts_with("--") && f.len() > 2 => {
                flags.push(f.split('=').next().unwrap_or(f).to_owned());
            }
            Some(f) if f.starts_with('-') && f.len() > 1 => flags.push(f.chars().take(2).collect()),
            other => positional.push(other),
        }
    }
    let bare = |w: &&Option<&str>| {
        w.is_some_and(|s| {
            !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_lowercase() || c == '-')
        })
    };
    let subcommand = positional.iter().take(2).find(bare).copied().flatten();
    json!({
        "argv0": cmd.name(),
        "subcommand": subcommand,
        "flags": flags,
        "positional_count": positional.len(),
        "unparsed": cmd.unparsed,
    })
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "rules_settings_tests.rs"]
mod settings_tests;

#[cfg(test)]
#[path = "rules_launchd_tests.rs"]
mod launchd_tests;

#[cfg(test)]
#[path = "rules_forms_tests.rs"]
mod forms_tests;
