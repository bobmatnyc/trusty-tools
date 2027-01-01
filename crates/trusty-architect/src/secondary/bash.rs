//! `_bash` and `_relay`: the Bash allowlist and the relay rule (#12286).
//!
//! Why: while a secondary user is served, the Architect may run only a short
//! list of commands, and every relay to a session must name a whitelisted
//! session, a granted class and the live request id (SPEC SU-10, SU-16, SU-19).
//! What: [`bash`] applies `DENY_PATTERNS` to the lowered command, then
//! `_scan_shell`, then `shlex.split` and the tmux / relay / script rules;
//! [`relay`] is `_relay`. The by-hand send the Architect's skills name,
//! `tmux copy-mode -q -t T \; send-keys -t T …`, is judged as the plain
//! `send-keys` it wraps (#14264 AC3).
//! Test: the `bash-*` and `relay-*` goldens in `tests/secondary_parity.rs`;
//! `the_documented_copy_mode_send_gets_the_plain_send_verdict_14264`,
//! `the_documented_enter_step_needs_a_granted_class_14264`.

use super::decide::Decision;
use super::pyerr::PyErr;
use super::registry::{Context, User};
use super::shell::{scan_shell, split};
use super::text::{DENY_PATTERNS, deny_pattern, find_class, find_req};
use crate::pyjson_load::{PyValue, loads};
use crate::pyval::{get, py_str, truthy};

fn deny(ctx: &Context, rule: &str, why: &str) -> Decision {
    Decision::new("deny", rule, why).with(ctx)
}

fn allow(ctx: &Context) -> Decision {
    Decision::new("allow", "SU-19", "allowed").with(ctx)
}

/// `_relay(to, text, user, ctx, deny, allow)`.
pub(crate) fn relay(
    to: Option<&PyValue>,
    text: Option<&PyValue>,
    user: &User,
    ctx: &Context,
) -> Decision {
    let to = match to {
        Some(PyValue::Str(t)) if user.sessions.contains(t) => t.clone(),
        other => {
            let mut d = deny(ctx, "SU-10", "target session is not whitelisted");
            d.target_session = other.filter(|v| truthy(v)).map_or_else(String::new, py_str);
            return d;
        }
    };
    let with_target = |mut d: Decision| {
        d.target_session.clone_from(&to);
        d
    };
    let Some(PyValue::Str(text)) = text else {
        return with_target(deny(ctx, "SU-16", "relay text missing"));
    };
    let (Some(class), Some(req)) = (find_class(text), find_req(text)) else {
        return with_target(deny(
            ctx,
            "SU-16",
            "relay lacks the class line or the request id",
        ));
    };
    if req != ctx.request_id {
        return with_target(deny(
            ctx,
            "SU-16",
            "relay lacks the class line or the request id",
        ));
    }
    let c = class.to_lowercase();
    let mut d = if user.classes.contains(&c) {
        allow(ctx)
    } else {
        deny(ctx, "SU-16", &format!("class {c} not granted"))
    };
    d.cls = c;
    with_target(d)
}

/// `_target(raw)`: `raw.lstrip("=").split(":", 1)[0]`.
fn target(raw: &str) -> String {
    let t = raw.trim_start_matches('=');
    t.split(':').next().unwrap_or(t).to_owned()
}

fn basename(t: &str) -> &str {
    t.rsplit('/').next().unwrap_or(t)
}

/// `tok` without a leading `copy-mode -q -t T ;` whose `send-keys` targets
/// the same `T` (#14264 AC3); any other `tok` as it is.
///
/// Why: the skills tell the Architect to leave copy mode in the same tmux
/// call as the send, so a scrolled-up pane opens no prompt. The allowlist
/// knew only a bare `send-keys`, so it refused the documented command.
/// What: `[tmux, copy-mode, -q, -t, T, ;, send-keys, -t, T, …]` becomes
/// `[tmux, send-keys, -t, T, …]`, which the relay rule then judges. Any other
/// spelling keeps its tokens, so it keeps its old verdict.
/// Test: `the_documented_copy_mode_send_gets_the_plain_send_verdict_14264`.
fn without_copy_mode(tok: Vec<String>) -> Vec<String> {
    if !documented_send(&tok) {
        return tok;
    }
    let mut plain = tok;
    plain.drain(1..6);
    plain
}

/// Whether `tok` starts `tmux copy-mode -q -t T ; send-keys -t T`.
fn documented_send(tok: &[String]) -> bool {
    match tok {
        [tmux, mode, q, t, to, semi, send, t2, to2, ..] => {
            tmux == "tmux"
                && mode == "copy-mode"
                && q == "-q"
                && t == "-t"
                && semi == ";"
                && send == "send-keys"
                && t2 == "-t"
                && to2 == to
        }
        _ => false,
    }
}

/// The target of the skills' submit step, `tmux copy-mode -q -t T ;
/// send-keys -t T Enter`, exactly; `None` for any other command.
///
/// Why: the skills send Enter as its own call after the typed text (#14264
/// AC3). The relay rule looks for a class line in the last word, so it
/// refused the bare `Enter`.
/// What: `Some(T)` (as [`target`] reads it) for those ten words and no other.
/// Test: `the_documented_enter_step_is_allowed_14264`,
/// `the_documented_enter_step_needs_a_granted_class_14264`.
fn documented_enter(tok: &[String]) -> Option<String> {
    let enter = tok.len() == 10 && tok[9] == "Enter" && documented_send(tok);
    enter.then(|| target(&tok[4]))
}

/// `_bash(cmd, user, ctx, d, deny, allow)`.
///
/// # Errors
/// `IndexError` when `shlex` yields no word, where the script indexes `tok[0]`.
pub(crate) fn bash(cmd: Option<&PyValue>, user: &User, ctx: &Context) -> Result<Decision, PyErr> {
    let Some(PyValue::Str(cmd)) =
        cmd.filter(|c| matches!(c, PyValue::Str(s) if !crate::pystr::strip(s).is_empty()))
    else {
        return Ok(deny(ctx, "SU-19", "empty command"));
    };
    let low: Vec<char> = cmd.to_lowercase().chars().collect();
    if let Some((pat, rule)) = (0..DENY_PATTERNS.len())
        .find(|&n| deny_pattern(n, &low))
        .map(|n| DENY_PATTERNS[n])
    {
        return Ok(deny(
            ctx,
            rule,
            &format!("command matches a denied pattern ({pat})"),
        ));
    }
    if let Some(bad) = scan_shell(cmd) {
        return Ok(deny(ctx, "SU-19", &format!("{bad} not allowed")));
    }
    let Ok(tok) = split(cmd) else {
        return Ok(deny(ctx, "SU-19", "unparseable command"));
    };
    // #14264 AC3: the documented submit step, and nothing wider.
    // #14264: with no granted class, Enter takes the plain send path and its deny.
    if let Some(tgt) = documented_enter(&tok).filter(|_| !user.classes.is_empty()) {
        let mut d = if user.sessions.contains(&tgt) {
            allow(ctx)
        } else {
            deny(ctx, "SU-10", "target session is not whitelisted")
        };
        d.target_session = tgt;
        return Ok(d);
    }
    // #14264: the documented by-hand send leaves copy mode first.
    let tok = without_copy_mode(tok);
    let Some(first) = tok.first() else {
        return Err(PyErr::msg("IndexError", "list index out of range"));
    };
    let names: Vec<&str> = tok.iter().map(|t| basename(t)).collect();
    if first == "tmux" {
        let sub = tok.get(1).map_or("", String::as_str);
        if sub == "list-sessions" || sub == "ls" {
            return Ok(allow(ctx));
        }
        if (sub == "capture-pane" || sub == "send-keys") && tok[2..].iter().any(|t| t == "-t") {
            let at = tok.iter().position(|t| t == "-t").unwrap_or(0) + 1;
            let tgt = tok.get(at).map_or_else(String::new, |t| target(t));
            if sub == "capture-pane" {
                let mut d = if user.sessions.contains(&tgt) {
                    allow(ctx)
                } else {
                    deny(ctx, "SU-10", "target session is not whitelisted")
                };
                d.target_session = tgt;
                return Ok(d);
            }
            let last = tok.last().cloned().map(PyValue::Str);
            return Ok(relay(Some(&PyValue::Str(tgt)), last.as_ref(), user, ctx));
        }
        return Ok(deny(ctx, "SU-19", "tmux verb not allowed"));
    }
    if names[0] == "relay.sh" && tok.len() >= 3 {
        let to = PyValue::Str(tok[1].clone());
        let text = PyValue::Str(tok[2..].join(" "));
        return Ok(relay(Some(&to), Some(&text), user, ctx));
    }
    let script = match names.as_slice() {
        [interp, s, ..] if ["python3", "python", "sh", "bash"].contains(interp) => *s,
        _ => "",
    };
    if script == "input-state.py" || script == "posted.sh" {
        return Ok(allow(ctx));
    }
    let create_d = tok.get(2..5).is_some_and(|w| w == ["create", "items", "D"]);
    if script == "dashboard-db.py" && create_d && tok.iter().any(|t| t == "--json") {
        let at = tok.iter().position(|t| t == "--json").unwrap_or(0) + 1;
        let Some(doc) = tok.get(at).and_then(|j| loads(j).ok()) else {
            return Ok(deny(ctx, "SU-34", "D item payload unparseable"));
        };
        let want = format!("secondary:{}", user.name);
        if matches!(doc, PyValue::Dict(_))
            && matches!(get(&doc, "source"), Some(PyValue::Str(s)) if *s == want)
        {
            return Ok(allow(ctx));
        }
        return Ok(deny(
            ctx,
            "SU-34",
            "dashboard write needs source=secondary:<name>",
        ));
    }
    Ok(deny(
        ctx,
        "SU-19",
        "command not on the secondary-user allowlist (default deny)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(cmd: &str) -> (&'static str, String) {
        verdict_with(cmd, &["research"])
    }

    /// The verdict for `cmd` from a user granted exactly `classes`.
    fn verdict_with(cmd: &str, classes: &[&str]) -> (&'static str, String) {
        let user = User {
            name: "zz-test".into(),
            active: true,
            sender_id: None,
            channels: vec![],
            channel_ids: vec![],
            sessions: vec!["tm-dummy-01".into()],
            classes: classes.iter().map(|c| (*c).to_owned()).collect(),
            palaces: vec![],
        };
        let ctx = Context {
            request_id: "r1".into(),
            user: "zz-test".into(),
            channel: "gchat".into(),
        };
        let d = bash(Some(&PyValue::Str(cmd.into())), &user, &ctx).expect("decision");
        (d.decision, d.rule)
    }

    /// 🔴 REGRESSION (#14264 AC3): the skills' by-hand send was refused as
    /// "tmux verb not allowed"; it now gets the plain `send-keys` verdict.
    #[test]
    fn the_documented_copy_mode_send_gets_the_plain_send_verdict_14264() {
        let cm = "tmux copy-mode -q -t '=tm-dummy-01:' \\; ";
        for text in ["'class: research req r1 look'", "'look'"] {
            let plain = format!("tmux send-keys -t '=tm-dummy-01:' {text}");
            let documented = format!("{cm}send-keys -t '=tm-dummy-01:' {text}");
            assert_eq!(verdict(&documented), verdict(&plain), "{documented}");
        }
        assert_eq!(
            verdict(&format!(
                "{cm}send-keys -t '=tm-dummy-01:' -l 'class: research req r1 a'"
            )),
            ("allow", "SU-19".to_owned())
        );
        // A session off the whitelist, a split target and a bare copy-mode stay refused.
        for cmd in [
            "tmux copy-mode -q -t '=tm-other:' \\; send-keys -t '=tm-other:' 'class: research req r1 a'",
            "tmux copy-mode -q -t '=tm-other:' \\; send-keys -t '=tm-dummy-01:' 'class: research req r1 a'",
            "tmux copy-mode -q -t '=tm-dummy-01:'",
        ] {
            assert_eq!(verdict(cmd).0, "deny", "{cmd}");
        }
    }

    /// 🔴 REGRESSION (#14264 AC3): the skills' submit step, a separate
    /// `copy-mode -q … ; send-keys … Enter`, was refused for want of a class
    /// line. That exact step is allowed; every other spelling keeps its deny.
    #[test]
    fn the_documented_enter_step_is_allowed_14264() {
        let cm = "tmux copy-mode -q -t '=tm-dummy-01:' \\; ";
        assert_eq!(
            verdict(&format!("{cm}send-keys -t '=tm-dummy-01:' Enter")),
            ("allow", "SU-19".to_owned())
        );
        for cmd in [
            "tmux send-keys -t '=tm-dummy-01:' Enter".to_owned(),
            format!("{cm}send-keys -t '=tm-dummy-01:' Enter Enter"),
            format!("{cm}send-keys -t '=tm-dummy-01:' -l Enter"),
            format!("{cm}send-keys -t '=tm-dummy-01:' Down"),
            format!("{cm}send-keys -t '=tm-dummy-01:' C-c"),
            "tmux copy-mode -q -t '=tm-other:' \\; send-keys -t '=tm-other:' Enter".to_owned(),
            "tmux copy-mode -q -t '=tm-other:' \\; send-keys -t '=tm-dummy-01:' Enter".to_owned(),
        ] {
            assert_eq!(verdict(&cmd).0, "deny", "{cmd}");
        }
    }

    /// 🔴 REGRESSION (#14264): the documented Enter step needs a granted
    /// class; a user with none is refused as a classless send is.
    #[test]
    fn the_documented_enter_step_needs_a_granted_class_14264() {
        let cmd = "tmux copy-mode -q -t '=tm-dummy-01:' \\; send-keys -t '=tm-dummy-01:' Enter";
        assert_eq!(
            verdict_with(cmd, &[]),
            verdict_with("tmux send-keys -t '=tm-dummy-01:' Enter", &[])
        );
        assert_eq!(verdict_with(cmd, &[]).0, "deny", "{cmd}");
    }
}
