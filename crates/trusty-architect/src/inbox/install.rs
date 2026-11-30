//! The push-hook installer: the port of `install-notify-hook.sh` (#12288).
//!
//! Why: each watched project carries one `Notification` hook entry pointing
//! at the receiver; a re-run must converge, never duplicate the entry or
//! leave a stale matcher.
//! What: [`install_hook`] takes `<project-dir> [--remove]`, refuses a
//! directory with no `.claude/`, drops every `Notification` entry whose
//! hooks hold this receiver's exact command, then on install appends one
//! `{matcher, hooks: [{type: command, command, timeout: 5}]}` entry; on
//! remove it drops an emptied `Notification` list and an emptied `hooks`
//! table. The file is written as `json.dump(indent=2, ensure_ascii=False)`
//! plus a newline through `<file>.tmp`, keys in their order.
//! Divergence: the hook command is this binary's `notify-supervisor` with the
//! inbox baked in ([`super::hook::hook_command`]); a malformed settings file
//! prints only the traceback's last line.
//! Test: `install_hook_matches_the_shell_goldens` (tests/inbox_parity.rs).

use std::path::Path;

use crate::profiles::odict::{dict, get, pairs, remove, set, text};
use crate::pyjson_load::{PyInt, PyValue, loads};
use crate::pyval::dumps;
use crate::writers::{Outcome, outcome};

/// `MATCHER`: the notification types that reach the supervisor.
pub const MATCHER: &str = "permission_prompt|idle_prompt|agent_needs_input";

fn ours(entry: &PyValue, cmd: &str) -> bool {
    let hooks = match get(entry, "hooks") {
        Some(PyValue::List(h)) => h.as_slice(),
        _ => &[],
    };
    hooks.iter().any(|h| {
        crate::profiles::odict::as_str(get(h, "type")) == Some("command")
            && crate::profiles::odict::as_str(get(h, "command")) == Some(cmd)
    })
}

fn crash(msg: String) -> Outcome {
    outcome(String::new(), format!("{msg}\n"), 1)
}

/// Why: `install-notify-hook.sh <project-dir> [--remove]`.
/// What: as the module doc says; `prog` names the command in the usage line.
/// Test: `install_hook_matches_the_shell_goldens`.
pub fn install_hook(args: &[String], notify_cmd: &str, prog: &str) -> Outcome {
    let Some(dir) = args.first().filter(|d| !d.is_empty()) else {
        return outcome(
            String::new(),
            format!("{prog}: usage: {prog} <project-dir> [--remove]\n"),
            1,
        );
    };
    let install = args.get(1).map(String::as_str) != Some("--remove");
    let settings = format!("{dir}/.claude/settings.json");
    if !Path::new(&format!("{dir}/.claude")).is_dir() {
        return outcome(
            String::new(),
            format!("error: {dir}/.claude does not exist \u{2014} not a Claude Code project\n"),
            1,
        );
    }
    let mut data = match std::fs::read(&settings) {
        Ok(b) => {
            let raw = String::from_utf8_lossy(&b).into_owned();
            let raw = crate::pystr::strip(&raw);
            if raw.is_empty() {
                PyValue::Dict(Vec::new())
            } else {
                match loads(raw) {
                    Ok(v) => v,
                    Err(e) => {
                        return crash(format!("json.decoder.JSONDecodeError: {}", e.py_str()));
                    }
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => PyValue::Dict(Vec::new()),
        Err(e) => return crash(crate::writers::errno_text(&e, &settings)),
    };
    if !matches!(data, PyValue::Dict(_)) {
        return crash(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            crate::pyval::type_name(&data)
        ));
    }
    let mut hooks = get(&data, "hooks")
        .cloned()
        .unwrap_or(PyValue::Dict(Vec::new()));
    if pairs(&hooks).is_none() {
        return crash(format!(
            "AttributeError: '{}' object has no attribute 'get'",
            crate::pyval::type_name(&hooks)
        ));
    }
    let mut notif: Vec<PyValue> = match get(&hooks, "Notification") {
        Some(PyValue::List(n)) => n.iter().filter(|e| !ours(e, notify_cmd)).cloned().collect(),
        Some(_) => return crash("AttributeError: hooks.Notification is not a list".to_owned()),
        None => Vec::new(),
    };
    if install {
        let hook = dict(vec![
            ("type", text("command")),
            ("command", text(notify_cmd)),
            ("timeout", PyValue::Int(PyInt::Small(5))),
        ]);
        notif.push(dict(vec![
            ("matcher", text(MATCHER)),
            ("hooks", PyValue::List(vec![hook])),
        ]));
        set(&mut hooks, "Notification", PyValue::List(notif));
        set(&mut data, "hooks", hooks);
    } else if !notif.is_empty() {
        set(&mut hooks, "Notification", PyValue::List(notif));
        set(&mut data, "hooks", hooks);
    } else if remove(&mut hooks, "Notification") {
        if pairs(&hooks).is_some_and(|p| !p.is_empty()) {
            set(&mut data, "hooks", hooks);
        } else {
            remove(&mut data, "hooks");
        }
    }
    let tmp = format!("{settings}.tmp");
    let body = format!("{}\n", dumps(&data, Some(2), false));
    let written = std::fs::create_dir_all(format!("{dir}/.claude"))
        .and_then(|()| std::fs::write(&tmp, body))
        .and_then(|()| std::fs::rename(&tmp, &settings));
    if let Err(e) = written {
        return crash(crate::writers::errno_text(&e, &tmp));
    }
    let verb = if install { "installed" } else { "removed" };
    outcome(format!("{verb}: {settings}\n"), String::new(), 0)
}
