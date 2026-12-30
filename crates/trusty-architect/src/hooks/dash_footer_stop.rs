//! The port of `dash-footer-stop.py`: the Stop hook that makes a final
//! Architect reply end with the dashboard footer (#12291 W3c-1).
//!
//! Why: the model forgets the footer line; the check must be deterministic.
//! What: [`decide`] reads the last assistant reply from the transcript. A
//! reply with text and no `Dashboard: [local](` marker is blocked with the
//! exact footer line; a reply whose footer counts differ from the store's is
//! blocked with the right line. It passes silently for `stop_hook_active`, a
//! subagent (`agent_id`), a headless run, a tool-only reply, a reply that
//! ends in a closed ` ```il ` block, and a reply to a dashboard chat post.
//! [`run`] is the script's `main`: stdin in, `{"decision": "block",
//! "reason": ...}` out, and any error prints nothing (fail open).
//! With [`Context::cycle`] set, a non-owner turn that ends in an il block
//! is counted ([`footer_cycle`]); every tenth prints `{"systemMessage":
//! <footer line>}`, which Claude Code shows the user without a second turn.
//!
//! Departures from the script, each marked `// #12291:` at its site:
//! - the chat prefix is `[<owner> chat ` built from [`Context::owner_name`]
//!   (`owner_name` of the instance config), where the script carries the
//!   owner's name as a literal;
//! - with no owner configured the turn is exempt (owner ruling: guards fail
//!   permissive) and [`Outcome::warning`] carries [`OWNER_UNSET`];
//! - a `transcript_path` that is a number is refused (the script's `open`
//!   reads it as a file descriptor);
//! - the footer comes from [`crate::dashboard::pydb::footer_line`], which
//!   skips the reminders read the script's `footer(store)` also makes.
//!
//! Test: `dash_footer_stop_matches_python_goldens` (tests/hooks_parity.rs),
//! `tests/hooks_fail_open.rs`, `tests/hooks_footer_cycle.rs`.

use std::path::Path;

use crate::dashboard::pydb::FooterLineError;
use crate::hooks::footer_cycle::{self, Step};
use crate::hooks::transcript::{last_assistant_text, last_prompt, last_turn};
use crate::hooks::turn_record::owner_prompt;
use crate::hooks::{HookError, Outcome, hook_object, stdin_text};
use crate::pyjson_load::PyValue;
use crate::pystr::{splitlines, strip};
use crate::pyval::{dumps, get, has};

/// `MARKER`: the start of the footer line.
pub const MARKER: &str = "Dashboard: [local](";
/// The block reason for a reply with no footer, before the footer line.
pub const MISSING: &str =
    "Reply is missing the dashboard footer. End your reply with this exact line:\n";
/// The block reason for a footer with stale counts, before the footer line.
pub const STALE: &str = "Footer counts are stale; replace it with this exact line:\n";
/// The one warning line of a run with no owner name configured (#12291).
pub const OWNER_UNSET: &str = "dash-footer-stop: no owner name configured (owner_name / ARCHITECT_OWNER_NAME); turn exempt, footer not checked";

/// What [`decide`] settled.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Print nothing.
    Pass,
    /// Block with this reason.
    Block(String),
    /// #12291: no owner name configured; pass, and warn once.
    OwnerUnset,
    /// A counted non-owner il-block turn ([`footer_cycle::advance`]).
    Cycle(Step),
}

/// What [`decide`] reads besides the hook payload.
pub struct Context<'a> {
    /// The process environment.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// The directory a relative `transcript_path` resolves against.
    pub cwd: &'a Path,
    /// The owner's name (`owner_name`); `""` or blank exempts the turn.
    pub owner_name: &'a str,
    /// The footer line (`footer_line()`), normally [`crate::dashboard::pydb::footer_line`].
    pub footer: &'a dyn Fn() -> Result<String, FooterLineError>,
    /// The footer-cycle counter file ([`footer_cycle::state_path`]); `None`
    /// leaves every il-block turn silent, as the script does.
    pub cycle: Option<&'a Path>,
}

impl Context<'_> {
    fn footer_line(&self) -> Result<String, HookError> {
        (self.footer)().map_err(|e| HookError::Footer(e.0))
    }
}

/// The byte offset just past the last ` ```il ` fence match (`ilio.FENCE`,
/// ```` ```il[ \t]*\n(.*?)``` ```` with `re.S`), or `None`.
pub fn last_fence_end(text: &str) -> Option<usize> {
    let (mut pos, mut last) = (0, None);
    while let Some(at) = text[pos..].find("```il").map(|i| pos + i) {
        let after = &text[at + 5..];
        let pad = after.len() - after.trim_start_matches([' ', '\t']).len();
        if !after[pad..].starts_with('\n') {
            pos = at + 1;
            continue;
        }
        let start = at + 5 + pad + 1;
        let Some(len) = text[start..].find("```") else {
            break;
        };
        pos = start + len + 3;
        last = Some(pos);
    }
    last
}

/// `ends_in_il_block(text)`: the last closed ` ```il ` fence is followed by
/// whitespace only.
pub fn ends_in_il_block(text: &str) -> bool {
    last_fence_end(text).is_some_and(|end| strip(&text[end..]).is_empty())
}

/// `_counts(line)`: everything after the first em dash, stripped.
fn counts(line: &str) -> &str {
    match line.split_once('\u{2014}') {
        Some((_, rest)) => strip(rest),
        None => strip(line),
    }
}

/// `stale_footer_reason(text)`: `None` when some line's footer counts match
/// the store's, else the stale reason with the right line.
fn stale_footer_reason(text: &str, ctx: &Context) -> Result<Option<String>, HookError> {
    let want = ctx.footer_line()?;
    let want = strip(&want);
    for line in splitlines(text) {
        if let Some(i) = line.find(MARKER)
            && counts(&line[i..]) == counts(want)
        {
            return Ok(None);
        }
    }
    Ok(Some(format!("{STALE}{want}")))
}

fn transcript_path(hook: &PyValue, cwd: &Path) -> Result<std::path::PathBuf, HookError> {
    match get(hook, "transcript_path") {
        Some(PyValue::Str(s)) => Ok(cwd.join(s)),
        // #12291: a number is a file descriptor to the script's `open`; refused here.
        _ => Err(HookError::TranscriptPath),
    }
}

/// Why: a final reply must end with the footer, and every exempt case must
/// pass without a forced second turn.
/// What: `decide(hook)`: the block reason, or a pass, in the script's order
/// (flags, headless, empty reply, marker present, trailing il block, chat
/// post, missing footer). No owner name configured is
/// [`Decision::OwnerUnset`], tested after the headless check. With
/// [`Context::cycle`] set, a trailing il block on a non-owner turn
/// ([`owner_prompt`] false) is [`Decision::Cycle`].
/// Test: `dash_footer_stop_matches_python_goldens`,
/// `chat_exemption_needs_an_owner_name`,
/// `owner_unset_fails_permissive_with_one_warning`,
/// `the_footer_is_delivered_on_every_tenth_non_owner_il_turn`,
/// `owner_replies_are_unchanged_by_the_cycle`.
///
/// # Errors
/// Every raise of the script: a payload that is not an object, no string
/// `transcript_path`, an unreadable or malformed transcript, a footer that
/// cannot be built.
pub(crate) fn decide(hook: &PyValue, ctx: &Context) -> Result<Decision, HookError> {
    if !matches!(hook, PyValue::Dict(_)) {
        return Err(HookError::InputShape(crate::pyval::type_name(hook)));
    }
    if has(hook, "stop_hook_active") || has(hook, "agent_id") {
        return Ok(Decision::Pass);
    }
    // Headless runs have no reader for the footer; the forced second turn costs tokens.
    let env = |k: &str| (ctx.env)(k);
    if env("CLAUDE_CODE_ENTRYPOINT").as_deref() == Some("sdk-cli")
        || env("CLAUDE_CODE_SESSION_ATTENDED").as_deref() == Some("0")
    {
        return Ok(Decision::Pass);
    }
    // #12291: owner ruling: with no owner name the hook cannot judge the turn; fail permissive.
    if strip(ctx.owner_name).is_empty() {
        return Ok(Decision::OwnerUnset);
    }
    let path = transcript_path(hook, ctx.cwd)?;
    let text = last_assistant_text(&path)?;
    if strip(&text).is_empty() {
        return Ok(Decision::Pass);
    }
    if text.contains(MARKER) {
        return Ok(stale_footer_reason(&text, ctx)?.map_or(Decision::Pass, Decision::Block));
    }
    if ends_in_il_block(&text) {
        let Some(state) = ctx.cycle else {
            return Ok(Decision::Pass);
        };
        // An owner turn stays exempt; only non-owner il-block turns count.
        // #13875: a turn the secondary guard brought in counts too.
        let (prompt, guarded) = last_turn(&path)?;
        if owner_prompt(&prompt) && !guarded {
            return Ok(Decision::Pass);
        }
        return footer_cycle::advance(state, || ctx.footer_line()).map(Decision::Cycle);
    }
    // The script reads the prompt before it tests the prefix; its raise counts.
    let prompt = last_prompt(&path)?;
    // #12291: the owner's name comes from config, never a literal.
    if prompt.starts_with(&format!("[{} chat ", ctx.owner_name)) {
        return Ok(Decision::Pass);
    }
    Ok(Decision::Block(format!("{MISSING}{}", ctx.footer_line()?)))
}

/// Why: the hook's whole contract is stdout and exit code.
/// What: `main()`: parses stdin, [`decide`]s, and prints
/// `json.dumps({"decision": "block", "reason": reason})` for a reason; any
/// error prints nothing. Exit is always 0. Nothing is sent; only the
/// footer-cycle counter is written. No owner name configured prints nothing
/// and sets [`Outcome::warning`]. A delivered cycle prints
/// `{"systemMessage": <footer line>}`; a counter warning rides in
/// [`Outcome::warning`].
/// Test: `dash_footer_stop_matches_python_goldens`,
/// `every_error_arm_prints_nothing_and_exits_zero`,
/// `owner_unset_fails_permissive_with_one_warning`,
/// `the_footer_is_delivered_on_every_tenth_non_owner_il_turn`,
/// `a_corrupt_counter_resets_to_zero_and_never_blocks`.
pub fn run(stdin: &[u8], ctx: &Context) -> Outcome {
    let r = stdin_text(stdin)
        .and_then(hook_object)
        .and_then(|hook| decide(&hook, ctx));
    let mut warning = None;
    let mut out = Outcome::from_result(r.map(|d| match d {
        Decision::Block(reason) => Some(object("decision", "block", Some(reason))),
        Decision::Cycle(Step::Deliver(line, warn)) => {
            warning = warn;
            Some(object("systemMessage", &line, None))
        }
        Decision::Cycle(Step::Quiet(warn)) => {
            warning = warn;
            None
        }
        Decision::OwnerUnset => {
            warning = Some(OWNER_UNSET.to_owned());
            None
        }
        Decision::Pass => None,
    }));
    // #12291: the warning rides beside stdout, never in it.
    out.warning = warning;
    out
}

/// `json.dumps({key: value})`, plus `"reason"` when given, ASCII-escaped.
fn object(key: &str, value: &str, reason: Option<String>) -> String {
    let mut pairs = vec![(key.to_owned(), PyValue::Str(value.to_owned()))];
    pairs.extend(reason.map(|r| ("reason".to_owned(), PyValue::Str(r))));
    dumps(&PyValue::Dict(pairs), None, true)
}
