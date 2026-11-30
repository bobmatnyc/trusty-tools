//! Delete-verb targets for the live-root rule, and the refusal of a recursive
//! delete the guard cannot resolve (#12231).
//!
//! Why: GP-054 passed a delete target to the census only when it named an
//! existing checkout, so `rm -rf "$w"` or `rm -rf "$(cat list)"` — which the
//! guard cannot expand — matched nothing and was allowed for every caller. It
//! also followed `cd`s in order, so `cd a || cd b && rm -rf t` was judged from
//! `b` only, though the shell may run it in `a`.
//! What: [`delete_verb_targets`] walks the command's steps with the shared
//! [`CwdTracker`] and the same-command [`VarTracker`], and returns every delete
//! target resolved against every directory the delete may run in. A recursive
//! delete (`rm -r`/`-R`/`--recursive`, `find … -delete`) whose target still
//! holds an expansion after that — `$x`, `${x}`, `$(…)`, a backtick, a `~` —
//! is refused ([`unresolved_delete_reason`]) unless the target is a fresh
//! `mktemp` path or sits under a temp root ([`under_temp_root`]). The refusal
//! fails closed: a form the guard cannot read is an expansion it cannot
//! perform.
//! A `cd` through an expansion marks every directory it leaves, and a later
//! relative `cd ..` keeps the mark; only an absolute literal `cd` clears it
//! ([`marked_cd`]). A command the step walk cannot place (a `case`, a
//! function) has every recursive delete in it judged, against every directory
//! any `cd` in it named.
//! Residual: an expansion's VALUE is never seen, so `/tmp/$x` with `x=../..`
//! leaves the temp root. Globs and braces (`.worktrees/t*`, `{a,b}`) are not
//! expanded against the census. A delete inside a script, `xargs`,
//! `find … -exec rm -rf {} +`, `sh -c "$v"`, `bash <<< '…'`, `trap '…'` or an
//! `eval` of a variable is invisible to any text rule (#12224); so are the
//! GNU abbreviation `rm --rec` and a rebinding through `eval`, `declare -n` or
//! `eval "$(…)"`.
//! Test: `refuses_a_recursive_delete_through_an_unresolved_expansion_12231`,
//! `refuses_a_recursive_delete_of_a_live_root_through_a_cd_branch_12231`,
//! `fails_closed_on_expansions_the_guard_cannot_perform_12231`,
//! `refuses_a_recursive_delete_in_a_case_arm_12231`,
//! `refuses_a_relative_cd_parent_after_an_unresolved_cd_12231`,
//! `allows_deletes_the_rule_keeps_12231`.
//!
//! [`CwdTracker`]: crate::commands::pm_guard_bash::main_checkout::cd_tracking::CwdTracker

use std::path::{Component, Path, PathBuf};

use super::vars::{ENV_NAMES, Trust, Value, VarTracker, reference_at, replace_reference};
use crate::commands::hook_rewrite::first_command_token;
use crate::commands::pm_guard_bash::destructive_delete::{DELETE_VERBS, delete_targets, verb_name};
use crate::commands::pm_guard_bash::main_checkout::cd_tracking::{CwdTracker, cd_destination};
use crate::commands::pm_guard_bash::shell_groups::{self, Step};
use crate::commands::pm_guard_bash::{PathEnv, resolve_target_path};
use crate::commands::program_word::resolve_program_word;

/// What a fresh `mktemp` variable stands for when it leads a target: a path
/// under `/tmp` that no live root can be, since `mktemp` just made it.
const MKTEMP_STAND_IN: &str = "/tmp/tm-pm-guard-mktemp";

/// Every delete-verb target in `command`, resolved against every directory the
/// delete may run in; `Err` with the refusal for a recursive delete whose
/// target the guard cannot resolve.
///
/// Why: see the module doc.
/// What: one walk of [`shell_groups::grouped_steps`]. Each step goes to the
/// [`VarTracker`] first; a `cd` step has its bound variables substituted
/// before the [`CwdTracker`] reads it. A delete verb is found the way the
/// destructive-delete rule finds it; only a verb in program position (or one
/// behind a wrapper the resolver cannot read) is judged for expansions, so
/// `echo rm -rf "$x"` is not refused.
/// Test: `refuses_a_recursive_delete_of_a_live_root_through_a_cd_branch_12231`,
/// `fails_closed_on_expansions_the_guard_cannot_perform_12231`.
pub(super) fn delete_verb_targets(
    command: &str,
    cwd: &Path,
    env: &PathEnv,
) -> Result<Vec<PathBuf>, String> {
    let groups = shell_groups::grouped_steps(command);
    let trust = Trust::new(command, &groups.steps, groups.parsed);
    let mut vars = VarTracker::new(command, trust, env);
    let mut tracker = CwdTracker::new(cwd, env);
    // #12231: an unplaced command loses the operators between its `cd`s, so
    // every directory any of them named is a candidate.
    let mut seen: Vec<PathBuf> = vec![cwd.to_path_buf()];
    let mut out = Vec::new();
    for step in groups.steps {
        vars.step(&step);
        let step = match step {
            Step::Command(text) if first_command_token(text.trim()).as_deref() == Some("cd") => {
                let text = substitute_all(&text, &vars);
                Step::Command(marked_cd(&text, tracker.cwds(), env, &vars).unwrap_or(text))
            }
            other => other,
        };
        let segment = tracker.step(step);
        for dir in tracker.cwds() {
            if !seen.contains(dir) {
                seen.push(dir.clone());
            }
        }
        let Some(segment) = segment else {
            continue;
        };
        let ctx = Ctx {
            vars: &vars,
            env,
            cwds: if groups.parsed { tracker.cwds() } else { &seen },
            parsed: groups.parsed,
        };
        ctx.judge_segment(segment.trim(), &mut out)?;
    }
    Ok(out)
}

/// A `cd` segment rewritten so an unresolved directory keeps its mark
/// (#12231); `None` when the `cd` needs no rewrite.
///
/// Why: `cd "$x" && cd .. && rm -rf t` and `cd "$x/.."` normalize `$x` away,
/// so the delete would be judged from a clean directory it may not run in.
/// What: when the destination has a `..` component and either it or a
/// directory the walk may stand in holds an expansion, the destination gains
/// that expansion as a last component, so the directory it leads to is still
/// unresolved. An absolute destination with no expansion is never rewritten,
/// so it replaces the mark.
/// Test: `refuses_a_relative_cd_parent_after_an_unresolved_cd_12231`,
/// `fails_closed_on_expansions_the_guard_cannot_perform_12231`.
fn marked_cd(text: &str, cwds: &[PathBuf], env: &PathEnv, vars: &VarTracker<'_>) -> Option<String> {
    let dest = cd_destination(text)?;
    if !dest.split('/').any(|c| c == "..") {
        return None;
    }
    let expanded = expand_known(&dest, Path::new("/"), env, vars);
    let exp = first_expansion(&expanded).or_else(|| {
        (!Path::new(&expanded).is_absolute())
            .then(|| {
                cwds.iter()
                    .find_map(|d| first_expansion(&d.to_string_lossy()))
            })
            .flatten()
    })?;
    let marked = format!("{dest}/{exp}");
    Some(format!("cd -- '{}'", marked.replace('\'', "'\\''")))
}

/// What one delete is judged against.
struct Ctx<'a> {
    vars: &'a VarTracker<'a>,
    env: &'a PathEnv,
    cwds: &'a [PathBuf],
    /// The step walk placed every command (#12231).
    parsed: bool,
}

impl Ctx<'_> {
    /// Push every target of the delete verb in `segment`, or refuse it.
    fn judge_segment(&self, segment: &str, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let Some(argv) = shlex::split(segment) else {
            // #12231 fail closed: an unparseable recursive delete naming an
            // expansion. Only a verb in program position, so prose with an
            // apostrophe that mentions `rm` and `$HOME` is not refused.
            let words: Vec<&str> = segment.split_whitespace().collect();
            let program = resolve_program_word(&words)
                .ok()
                .and_then(|w| words.get(w.index).copied());
            if program.is_some_and(|w| DELETE_VERBS.contains(&verb_name(w)))
                && let Some(exp) = first_expansion(segment)
            {
                return Err(unresolved_delete_reason(segment, &exp));
            }
            return Ok(());
        };
        let resolved = resolve_program_word(&argv);
        if resolved.is_ok_and(|w| w.lookup) {
            return Ok(());
        }
        let program_at = resolved.ok().map(|w| w.index).filter(|&at| {
            argv.get(at)
                .is_some_and(|w| DELETE_VERBS.contains(&verb_name(w)))
        });
        let Some(at) = program_at.or_else(|| {
            argv.iter()
                .position(|tok| DELETE_VERBS.contains(&verb_name(tok)))
        }) else {
            return Ok(());
        };
        let verb = verb_name(&argv[at]);
        let tail = &argv[at + 1..];
        // #12231: judge expansions only where the verb surely runs, or
        // anywhere in a command the step walk could not place.
        let judged = (program_at.is_some() || resolved.is_err() || !self.parsed)
            && is_recursive_delete(verb, tail);
        let refuse =
            |exp: &str| unresolved_delete_reason(&format!("{verb} {}", tail.join(" ")), exp);
        for target in delete_targets(verb, tail) {
            let spelled = match self.spelling(&target) {
                Ok(spelled) => spelled,
                Err(exp) if judged => return Err(refuse(&exp)),
                Err(_) => continue,
            };
            for cwd in self.cwds {
                if judged && let Some(exp) = self.unresolved(&spelled, cwd) {
                    return Err(refuse(&exp));
                }
                out.push(resolve_target_path(&spelled, cwd, self.env));
            }
        }
        Ok(())
    }

    /// `target` with each bound variable substituted; `Err` with the
    /// reference when it names an environment variable the command
    /// reassigned to a value the guard does not know.
    fn spelling(&self, target: &str) -> Result<String, String> {
        for (at, _) in target.match_indices('$') {
            if let Some((name, _)) = reference_at(&target[at..])
                && ENV_NAMES.contains(&name.as_str())
                && self.vars.bound(&name).is_none()
                && self.vars.assigns(&name)
            {
                return Err(format!("${name}"));
            }
        }
        Ok(substitute_all(target, self.vars))
    }

    /// The expansion that keeps `target`, run from `cwd`, from resolving;
    /// `None` when it resolves or sits under a temp root.
    fn unresolved(&self, target: &str, cwd: &Path) -> Option<String> {
        let expanded = expand_known(target, cwd, self.env, self.vars);
        if let Some(exp) = first_expansion(&expanded) {
            return (!under_temp_root(&expanded, self.env)).then_some(exp);
        }
        if Path::new(&expanded).is_absolute() {
            return None;
        }
        first_expansion(&cwd.to_string_lossy())
    }
}

/// Whether `verb` with `tail` deletes a directory tree: `rm` with `-r`, `-R`
/// or `--recursive` before any `--`, or `find` with `-delete`.
fn is_recursive_delete(verb: &str, tail: &[String]) -> bool {
    match verb {
        "find" => tail.iter().any(|t| t == "-delete"),
        "rm" => tail.iter().take_while(|t| *t != "--").any(|t| {
            t == "--recursive"
                || (t.starts_with('-') && !t.starts_with("--") && t.contains(['r', 'R']))
        }),
        _ => false,
    }
}

/// `text` with every variable the command surely bound substituted. A
/// `mktemp` variable is substituted only where it leads the text and no `..`
/// follows it.
fn substitute_all(text: &str, vars: &VarTracker<'_>) -> String {
    let mut out = text.to_string();
    let mut names: Vec<String> = text
        .match_indices('$')
        .filter_map(|(at, _)| reference_at(&text[at..]).map(|(name, _)| name))
        .collect();
    names.dedup();
    for name in names {
        match vars.bound(&name) {
            Some(Value::Literal(value)) => out = replace_reference(&out, &name, value),
            Some(Value::Mktemp) => {
                if let Some((found, len)) = reference_at(&out)
                    && found == name
                    && !out[len..].split('/').any(|c| c == "..")
                {
                    out = format!("{MKTEMP_STAND_IN}{}", &out[len..]);
                }
            }
            None => {}
        }
    }
    out
}

/// `token` with `$TMPDIR`, `$TMP`, `$HOME`, `$PWD` (as `cwd`) and a leading
/// `~` expanded, each only as a whole name and only when the command did not
/// assign it; anything else is left for [`first_expansion`].
fn expand_known(token: &str, cwd: &Path, env: &PathEnv, vars: &VarTracker<'_>) -> String {
    let mut out = token.to_string();
    if (out == "~" || out.starts_with("~/"))
        && let Some(home) = env.home.as_deref()
    {
        out = format!("{home}{}", &out[1..]);
    }
    let pwd = cwd.to_string_lossy().into_owned();
    for (name, value) in [
        ("TMPDIR", env.tmpdir.as_deref()),
        ("TMP", env.tmp.as_deref()),
        ("HOME", env.home.as_deref()),
        ("PWD", Some(pwd.as_str())),
    ] {
        if let Some(value) = value
            && !vars.assigns(name)
        {
            out = replace_reference(&out, name, value);
        }
    }
    out
}

/// The first expansion left in `text`: a `$` form, a backtick, or a path
/// component starting with `~`. A `$` before `/` or at the end is literal.
fn first_expansion(text: &str) -> Option<String> {
    let dollar = text.char_indices().find_map(|(at, c)| {
        let next = text[at + 1..].chars().next();
        (c == '$' && next.is_some_and(|n| n != '/')).then_some(at)
    });
    let tick = text.find('`');
    match (dollar, tick) {
        (Some(d), t) if t.is_none_or(|t| d < t) => Some(expansion_at(&text[d..])),
        (_, Some(_)) => Some("`".to_string()),
        _ => text
            .split('/')
            .find(|c| c.starts_with('~'))
            .map(str::to_string),
    }
}

/// The `$` form at the start of `text`, as a refusal quotes it.
fn expansion_at(text: &str) -> String {
    if text.starts_with("$(") {
        return "$(".to_string();
    }
    if let Some(inner) = text.strip_prefix("${") {
        let end = inner.find('}').map_or(inner.len(), |e| e + 1);
        return format!("${{{}", &inner[..end]);
    }
    if let Some((name, _)) = reference_at(text) {
        return format!("${name}");
    }
    text.chars().take(2).collect()
}

/// Whether `expanded`, an absolute target, has a literal directory prefix at
/// or under `$TMPDIR`, `$TMP`, `/tmp` or `/private/tmp`, and no `..` after it.
fn under_temp_root(expanded: &str, env: &PathEnv) -> bool {
    let path = Path::new(expanded);
    if !path.is_absolute() {
        return false;
    }
    let components: Vec<Component<'_>> = path.components().collect();
    let Some(cut) = components
        .iter()
        .position(|c| first_expansion(&c.as_os_str().to_string_lossy()).is_some())
    else {
        return false;
    };
    if components[cut..]
        .iter()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let prefix: PathBuf = components[..cut].iter().collect();
    let prefix = resolve_target_path(&prefix.to_string_lossy(), Path::new("/"), env);
    [
        env.tmpdir.as_deref(),
        env.tmp.as_deref(),
        Some("/tmp"),
        Some("/private/tmp"),
    ]
    .into_iter()
    .flatten()
    .filter(|root| Path::new(root).is_absolute())
    .any(|root| prefix.starts_with(root))
}

/// The GP-054 refusal for a recursive delete through an expansion (#12231).
fn unresolved_delete_reason(argv: &str, expansion: &str) -> String {
    format!(
        "Removal denied — `{argv}` names its target through the unresolved shell expansion \
         `{expansion}`. The guard cannot tell whether that path is a live tm session's project \
         root or a live tmux pane's working directory, so a recursive delete through an \
         expansion is refused for every caller. Write the path out in full, assign the variable \
         from `mktemp` in the same command, or keep the target under `$TMPDIR`, `$TMP` or `/tmp`."
    )
}
