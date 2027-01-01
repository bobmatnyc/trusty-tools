//! `decide()`: one PreToolUse call to allow, deny or inactive (#12286).
//!
//! Why: Guard A (a per-user session whitelist) and Guard B (interaction
//! classes; ops never) are enforced here, in the Architect's own hook and,
//! for the channel tools and ops agents, in every PM's (SPEC SU-3, SU-19..21).
//! What: [`decide`] is `secondary_users.decide`: a malformed call denies
//! (SU-20); the `pm` role runs `_decide_pm`, the `architect` role
//! `_decide_architect`, rule for rule and in the script's order.
//! The owner's name in two deny reasons comes from [`Guard::owner`]
//! (instance config), never from this crate.
//! Test: the `agent-*`, `relay-*`, `gchat-*`, `memory-*`, `read-*`,
//! `write-*`, `reg-*`, `ctx-*`, `burst-*` and `pm-*` goldens.

use std::path::Path;

use super::bash::{bash, relay};
use super::fsio::{exists, read_text};
use super::pyerr::PyErr;
use super::registry::{Context, User, load_context, load_registry};
use super::text::sensitive_path;
use super::time::Stamp;
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{get, py_str, truthy};

/// `ARCHITECT_SESSION`.
pub(crate) const ARCHITECT_SESSION: &str = "tm-architect";
const RECIPIENT_KEYS: [&str; 11] = [
    "space",
    "space_id",
    "user",
    "user_id",
    "recipient",
    "to",
    "cc",
    "bcc",
    "channel",
    "channel_id",
    "dm",
];
const WRITE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
const READ_TOOLS: [&str; 3] = ["Read", "Grep", "Glob"];
const OPS_AGENTS: [&str; 7] = [
    "ops",
    "local-ops",
    "vercel-ops",
    "gcp-ops",
    "aws-ops",
    "secrets-manager",
    "version-control",
];
const AGENT_CLASS: [(&str, &str); 10] = [
    ("research", "research"),
    ("research-agent", "research"),
    ("documentation", "research"),
    ("explore", "research"),
    ("ticketing", "ticketing"),
    ("code-analyzer", "review"),
    ("code-critic", "review"),
    ("critic", "review"),
    ("qa", "review"),
    ("code-reviewer", "review"),
];
const CHANNEL_REPLY_TOOLS: [(&str, &[&str]); 2] = [
    ("mcp__gchat-mcp__", &["gchat_answer", "gchat_notify_review"]),
    ("mcp__slack-mcp__", &["slack_send_message"]),
];
const MEMORY_READ_TOOLS: [&str; 2] = ["memory_recall", "memory_search"];

/// The hook role: the Architect's own hook or a PM session's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// `--role architect`.
    Architect,
    /// `--role pm`.
    Pm,
}

/// What `decide` reads besides the call.
pub(crate) struct Guard<'a> {
    /// `users_dir()`, already in `pathlib` form.
    pub(crate) dir: &'a Path,
    /// `_now()`.
    pub(crate) now: Stamp,
    /// `current_session()`, asked only by the `pm` role.
    pub(crate) session: &'a dyn Fn() -> String,
    /// The owner's name for the SU-8 and SU-22 reasons.
    pub(crate) owner: &'a str,
}

/// `Decision`: `decision` is `allow`, `deny` or `inactive`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decision {
    /// `allow`, `deny` or `inactive`.
    pub decision: &'static str,
    /// The SPEC rule id.
    pub rule: String,
    /// Why, for the deny message.
    pub reason: String,
    /// The requester, when known.
    pub user: String,
    /// The request id, when known.
    pub request_id: String,
    /// The requester's channel, when known.
    pub channel: String,
    /// The interaction class.
    pub cls: String,
    /// The relay target.
    pub target_session: String,
    /// The `Agent` / `Task` subagent type.
    pub agent_type: String,
}

impl Decision {
    pub(crate) fn inactive() -> Self {
        Self {
            decision: "inactive",
            ..Self::default()
        }
    }

    pub(crate) fn new(decision: &'static str, rule: &str, reason: &str) -> Self {
        Self {
            decision,
            rule: rule.into(),
            reason: reason.into(),
            ..Self::default()
        }
    }

    /// The requester fields (`**base`).
    pub(crate) fn with(mut self, ctx: &Context) -> Self {
        self.user = ctx.user.clone();
        self.request_id = ctx.request_id.clone();
        self.channel = ctx.channel.clone();
        self
    }
}

/// `t` ends with `suffix` as `re`'s `$` reads it (before one final `\n` too).
fn ends(t: &str, suffix: &str) -> bool {
    t.strip_suffix('\n').unwrap_or(t).ends_with(suffix) || t.ends_with(suffix)
}

/// `is_ops_agent(t)`.
pub(crate) fn is_ops_agent(t: &str) -> bool {
    let t = t.to_lowercase();
    let bare = t.strip_suffix('\n').unwrap_or(&t);
    OPS_AGENTS.contains(&t.as_str()) || bare == "ops" || ends(&t, "-ops") || t.contains("deploy")
}

/// `agent_class(t)`.
fn agent_class(t: &str) -> Option<&'static str> {
    let t = t.to_lowercase();
    if let Some((_, c)) = AGENT_CLASS.iter().find(|(k, _)| *k == t) {
        return Some(c);
    }
    ends(&t, "-engineer").then_some("code")
}

/// `call_text(call)`: the first string among the call's text fields.
pub(crate) fn call_text(call: &PyValue) -> String {
    let inp = get(call, "tool_input");
    [
        "prompt",
        "message",
        "command",
        "text",
        "content",
        "description",
    ]
    .iter()
    .find_map(|k| match inp.and_then(|i| get(i, k)) {
        Some(PyValue::Str(s)) => Some(s.clone()),
        _ => None,
    })
    .unwrap_or_default()
}

fn str_of(v: Option<&PyValue>) -> Option<&str> {
    match v {
        Some(PyValue::Str(s)) => Some(s),
        _ => None,
    }
}

/// `decide(call, role, d, now)`.
///
/// Why: the single allow/deny function both hook roles share (module doc).
/// What: SU-20 for a call without a string `tool_name` or with a non-dict
/// `tool_input`; otherwise the role's rules.
/// Test: the `malformed-*` goldens and every `pre-tool` golden.
///
/// # Errors
/// The exception the script would raise inside `decide` (an `IndexError`
/// on an argv `shlex` reads as empty).
pub(crate) fn decide(call: &PyValue, role: Role, g: &Guard<'_>) -> Result<Decision, PyErr> {
    let empty = PyValue::Dict(Vec::new());
    let tool = str_of(get(call, "tool_name")).filter(|t| !t.is_empty());
    let inp = get(call, "tool_input").unwrap_or(&empty);
    let (Some(tool), PyValue::Dict(_)) = (tool, inp) else {
        return Ok(Decision::new("deny", "SU-20", "malformed hook call"));
    };
    match role {
        Role::Pm => decide_pm(tool, inp, g),
        Role::Architect => decide_architect(tool, inp, g),
    }
}

fn recipients(inp: &PyValue) -> Vec<String> {
    let mut out = Vec::new();
    for k in RECIPIENT_KEYS {
        match get(inp, k) {
            Some(PyValue::List(items)) => out.extend(
                items
                    .iter()
                    .filter_map(|x| str_of(Some(x)).map(str::to_owned)),
            ),
            Some(PyValue::Str(s)) => out.push(s.clone()),
            _ => {}
        }
    }
    out
}

/// Why: `_decide_pm`, which the routed hook now runs on every call (#12286).
/// What: inactive in the Architect session, else [`pm_rules`]. The session
/// is asked only when a rule would deny: the rules only read files, so the
/// answer is the script's, and a call no rule denies costs no tmux spawn.
/// Test: the `pm-*` goldens (`pm-architect-session`),
/// `hook_program_denies_ops_agent_and_sendmessage_to_a_secondary_user`.
fn decide_pm(tool: &str, inp: &PyValue, g: &Guard<'_>) -> Result<Decision, PyErr> {
    // #12286: rules first, session second; same result, fewer lookups.
    let d = pm_rules(tool, inp, g)?;
    if d.decision == "inactive" || (g.session)() == ARCHITECT_SESSION {
        return Ok(Decision::inactive());
    }
    Ok(d)
}

/// The users-directory files only the Architect may edit (SU-8), each with
/// the name its deny reason gives it. Only the write tools are checked: a
/// `Bash` command that writes one of these files is not covered.
// #12286: `current.json` too; a forged live request would let the
// `architect` role allow a channel reply the `pm` role's SU-3 denies.
// #13886: `pending.json` too; a forged request would run with a user's grants.
const ARCHITECT_ONLY_FILES: [(&str, &str); 3] = [
    ("registry.json", "registry"),
    ("current.json", "request file"),
    ("pending.json", "staged request"),
];

/// Why: the `pm` rules of `_decide_pm` after its session check.
/// What: SU-8 for a write tool on a file in [`ARCHITECT_ONLY_FILES`] (by
/// its `local/users/` suffix or its path in the users directory; the path is
/// `file_path`, or NotebookEdit's `notebook_path`), SU-21,
/// then SU-3 and the registry's SU-20; else inactive.
/// Test: the `pm-*` goldens,
/// `a_pm_session_cannot_forge_a_live_request`,
/// `a_pm_session_cannot_write_the_staged_request` (tests/hooks_guard.rs).
fn pm_rules(tool: &str, inp: &PyValue, g: &Guard<'_>) -> Result<Decision, PyErr> {
    if WRITE_TOOLS.contains(&tool) {
        // #13886: NotebookEdit names its file `notebook_path`.
        let paths: Vec<String> = ["file_path", "notebook_path"]
            .into_iter()
            .filter_map(|k| get(inp, k))
            .map(py_str)
            .collect();
        for (file, label) in ARCHITECT_ONLY_FILES {
            let exact = g.dir.join(file).to_string_lossy().into_owned();
            let suffix = format!("local/users/{file}");
            if paths.iter().any(|p| p.ends_with(&suffix) || *p == exact) {
                let why = format!(
                    "{label} writes are {}-only; only tm-architect may edit it",
                    g.owner
                );
                return Ok(Decision::new("deny", "SU-8", &why));
            }
        }
        return Ok(Decision::inactive());
    }
    if tool == "Agent" || tool == "Task" {
        let ctx = load_context(g.dir, g.now).ok().flatten();
        if let (Some(ctx), Some(t)) = (ctx, str_of(get(inp, "subagent_type")))
            && is_ops_agent(t)
        {
            let why = "ops agents are excluded while a secondary-user request is active";
            let mut d = Decision::new("deny", "SU-21", why);
            d.user = ctx.user;
            d.request_id = ctx.request_id;
            d.agent_type = t.to_owned();
            return Ok(d);
        }
        return Ok(Decision::inactive());
    }
    if tool.starts_with("mcp__gchat-mcp__") {
        return Ok(Decision::new(
            "deny",
            "SU-3",
            "channel tools are reserved for the Architect session",
        ));
    }
    let channelish = tool.starts_with("mcp__slack-mcp__")
        || tool.starts_with("mcp__gworkspace-mcp__")
        || tool == "SendMessage";
    if !channelish {
        return Ok(Decision::inactive());
    }
    let users = match load_registry(g.dir, false) {
        Ok(u) => u,
        Err(e) if e.text.contains("missing") => return Ok(Decision::inactive()),
        Err(e) => {
            let why = format!("registry unusable, channel tool denied: {}", e.text);
            return Ok(Decision::new("deny", "SU-20", &why));
        }
    };
    let registered = |r: &String| {
        users
            .iter()
            .any(|u| u.name == *r || u.channel_ids.contains(r))
    };
    if recipients(inp).iter().any(registered) {
        return Ok(Decision::new(
            "deny",
            "SU-3",
            "recipient is a registered secondary user",
        ));
    }
    Ok(Decision::inactive())
}

/// Reads `burst.json` as `_decide_architect` does: `Some(reason)` denies.
// #13886: `run` asks it too.
pub(super) fn burst_denies(d: &Path, user: &str, owner: &str) -> Option<String> {
    let f = d.join("burst.json");
    if !exists(&f) {
        return None;
    }
    let parsed = read_text(&f).ok().and_then(|t| loads(&t).ok());
    match parsed {
        None => Some("burst flag unreadable".into()),
        Some(PyValue::Dict(m)) if !m.iter().any(|(k, _)| k == user) => None,
        Some(_) => Some(format!(
            "user suspended after a denial burst; {owner} must answer"
        )),
    }
}

fn decide_architect(tool: &str, inp: &PyValue, g: &Guard<'_>) -> Result<Decision, PyErr> {
    if !exists(&g.dir.join("current.json")) {
        return Ok(Decision::inactive());
    }
    let agent = get(inp, "subagent_type");
    let is_agent = tool == "Agent" || tool == "Task";
    if let (true, Some(a)) = (is_agent, str_of(agent).filter(|a| is_ops_agent(a))) {
        // Best-effort identity for the audit row; the registry is never read here.
        let mut d = Decision::new("deny", "SU-14", "ops is excluded always");
        if let Ok(Some(c)) = load_context(g.dir, g.now) {
            d = d.with(&c);
        }
        d.agent_type = a.to_owned();
        return Ok(d);
    }
    let loaded = load_context(g.dir, g.now).and_then(|c| Ok((c, load_registry(g.dir, true)?)));
    let (ctx, users) = match loaded {
        // `load_context` cannot answer None here: current.json exists, but a
        // race can remove it; Python would then raise TypeError on None.
        Ok((Some(c), users)) => (c, users),
        Ok((None, _)) => return Err(PyErr::not_subscriptable("NoneType")),
        Err(e) => {
            return Ok(Decision::new(
                "deny",
                "SU-20",
                &format!("fail closed: {}", e.text),
            ));
        }
    };
    let deny = |rule: &str, why: &str| Decision::new("deny", rule, why).with(&ctx);
    let Some(user) = users.iter().find(|u| u.name == ctx.user && u.active) else {
        return Ok(deny("SU-20", "user unknown or suspended"));
    };
    if let Some(why) = burst_denies(g.dir, &ctx.user, g.owner) {
        return Ok(deny("SU-22", &why));
    }
    let allow = || Decision::new("allow", "SU-19", "allowed").with(&ctx);
    if is_agent {
        let Some(c) = str_of(agent).and_then(agent_class) else {
            let mut d = deny("SU-19", "agent type not mapped to a class (default deny)");
            d.agent_type = agent.filter(|a| truthy(a)).map_or_else(String::new, py_str);
            return Ok(d);
        };
        let mut d = if user.classes.iter().any(|x| x == c) {
            allow()
        } else {
            deny("SU-19", &format!("class {c} not granted"))
        };
        d.cls = c.to_owned();
        d.agent_type = str_of(agent).unwrap_or_default().to_owned();
        return Ok(d);
    }
    if tool == "SendMessage" {
        return Ok(relay(get(inp, "to"), get(inp, "message"), user, &ctx));
    }
    if tool == "Bash" {
        return bash(get(inp, "command"), user, &ctx);
    }
    Ok(other_tool(tool, inp, user, &ctx))
}

/// The channel, memory, file and default rules of `_decide_architect`.
fn other_tool(tool: &str, inp: &PyValue, user: &User, ctx: &Context) -> Decision {
    let deny = |rule: &str, why: &str| Decision::new("deny", rule, why).with(ctx);
    let allow = || Decision::new("allow", "SU-19", "allowed").with(ctx);
    for (prefix, names) in CHANNEL_REPLY_TOOLS {
        if let Some(rest) = tool.strip_prefix(prefix) {
            if !names.contains(&rest) {
                return deny("SU-19", "channel tool not allowed for replies");
            }
            if recipients(inp)
                .iter()
                .any(|r| !user.channel_ids.contains(r))
            {
                return deny("SU-19", "reply recipient is not the requester's channel");
            }
            return allow();
        }
    }
    if [
        "mcp__gchat-mcp__",
        "mcp__slack-mcp__",
        "mcp__gworkspace-mcp__",
    ]
    .iter()
    .any(|p| tool.starts_with(p))
    {
        return deny("SU-19", "channel tool not allowed");
    }
    if tool.starts_with("mcp__trusty-memory__") {
        let verb = tool.rsplit_once("__").map_or("", |(_, v)| v);
        let palace = str_of(get(inp, "palace"));
        let granted =
            palace.is_some_and(|p| user.palaces.iter().any(|x| str_of(Some(x)) == Some(p)));
        if MEMORY_READ_TOOLS.contains(&verb) && granted {
            return allow();
        }
        return deny("SU-19", "memory write, or palace not granted to this user");
    }
    if WRITE_TOOLS.contains(&tool) {
        let fp = get(inp, "file_path").map_or_else(String::new, py_str);
        let rule = if fp.contains("registry.json") {
            "SU-8"
        } else {
            "SU-19"
        };
        return deny(rule, "no file writes while serving a secondary user");
    }
    if READ_TOOLS.contains(&tool) {
        let p = get(inp, "file_path")
            .filter(|v| truthy(v))
            .or_else(|| get(inp, "path"));
        return match str_of(p) {
            Some(p) if !sensitive_path(p) => allow(),
            _ => deny("SU-27", "path missing or private"),
        };
    }
    if tool == "TodoWrite" {
        return allow();
    }
    deny(
        "SU-19",
        "tool not allowed while serving a secondary user (default deny)",
    )
}
