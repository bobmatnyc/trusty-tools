//! #14510: a kill of the shared tmux server is refused typed and in a script,
//! with `[pm_guard] enabled` on and off.
//!
//! Why: on 2026-12-27 a subagent's Bash call ran a wrapper script, which ran a
//! second script, whose EXIT trap ended the fleet's tmux server. The host had
//! `[pm_guard] enabled = false`, so no kill rule ran; with the guard on, a
//! finding in a script was only logged. The owner ruled "Block it everywhere".
//! What: every case is TEXT handed to a hook as its stdin payload. No case
//! runs a command or a script, and `$TMUX` names a socket under a temp folder,
//! so no tmux server is touched. "Off" runs `tm hook --egress-guard`, the hook
//! that stays registered; "on" runs it and `tm hook --pm-guard`.
//! Test: `cargo test -p trusty-mpm --test integration tm_hook_tmux_kill_server_14510::`.

use crate::common;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The main session, and a subagent.
const CALLERS: [bool; 2] = [false, true];

/// A temp folder holding the hook's home, project and scripts.
struct Host {
    _dir: tempfile::TempDir,
    root: PathBuf,
    on: bool,
}

impl Host {
    /// A host whose user config sets `[pm_guard] enabled` to `on`.
    fn new(on: bool) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(dir.path()).expect("canonical tempdir");
        for sub in ["home/.trusty-mpm", "project", "s"] {
            std::fs::create_dir_all(root.join(sub)).expect("mkdir");
        }
        std::fs::write(
            root.join("home/.trusty-mpm/config.toml"),
            format!("[pm_guard]\nenabled = {on}\n"),
        )
        .expect("write config");
        common::write_disk_threshold(&root.join("home"), 100);
        Self {
            _dir: dir,
            root,
            on,
        }
    }

    /// Write script `name` and return its path as text.
    fn script(&self, name: &str, body: &str) -> String {
        let path = self.root.join("s").join(name);
        std::fs::write(&path, body).expect("write script");
        path.display().to_string()
    }

    /// The stdout of `tm hook <mode>` for a Bash call of `command`.
    fn hook(&self, mode: &str, command: &str, subagent: bool) -> String {
        let project = self.root.join("project");
        let tmux = format!("{},4242,0", self.root.join("tmux-0/default").display());
        let mut cmd = common::tm_command_in(&self.root.join("home"));
        cmd.args(["--url", "http://127.0.0.1:1", "hook", mode])
            .current_dir(&project)
            .env("TRUSTY_DATA_DIR_OVERRIDE", self.root.join("data"))
            .env("CLAUDE_PROJECT_DIR", &project)
            .env("TRUSTY_MPM_SESSION_PROFILE", "pm")
            .env("TMUX", tmux);
        for name in [
            "TRUSTY_MPM_ALLOW_HOST_STATE",
            "TRUSTY_MPM_DISABLE_HOOKS",
            "CLAUDE_MPM_SUB_AGENT",
            "TRUSTY_MPM_PM_UNRESTRICTED",
            "TRUSTY_MPM_PM_DENY_BY_DEFAULT",
            "TMUX_TMPDIR",
            "TMUX_PANE",
        ] {
            cmd.env_remove(name);
        }
        let mut payload = serde_json::json!({
            "hook_event_name": "PreToolUse",
            "session_id": "s-14510",
            "cwd": project.display().to_string(),
            "tool_name": "Bash",
            "tool_input": { "command": command },
        });
        if subagent {
            payload["agent_id"] = serde_json::json!("a-14510");
            payload["agent_type"] = serde_json::json!("engineer");
        }
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn tm hook");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(payload.to_string().as_bytes())
            .expect("write stdin");
        let out = child.wait_with_output().expect("wait");
        assert!(out.status.success(), "a hook exits 0: {out:?}");
        String::from_utf8(out.stdout).expect("utf-8 stdout")
    }

    /// The refusals the registered hooks print for one call.
    fn refusals(&self, command: &str, subagent: bool) -> Vec<String> {
        let modes: &[&str] = if self.on {
            &["--pm-guard", "--egress-guard"]
        } else {
            &["--egress-guard"]
        };
        modes
            .iter()
            .map(|mode| self.hook(mode, command, subagent))
            .filter(|out| out.contains("\"deny\""))
            .collect()
    }

    /// Assert exactly one refusal by this rule, for both callers.
    fn assert_refused(&self, command: &str) {
        for subagent in CALLERS {
            let found = self.refusals(command, subagent);
            let case = format!("on={} subagent={subagent} {command}", self.on);
            assert_eq!(found.len(), 1, "one call, one refusal: {case}: {found:?}");
            for part in ["GP-050", "#10665", "env -u TMUX", "-S <absolute"] {
                assert!(found[0].contains(part), "{case}: no {part}: {}", found[0]);
            }
        }
    }

    /// Assert no refusal by this rule, for both callers.
    fn assert_runs(&self, command: &str) {
        for subagent in CALLERS {
            let found = self.refusals(command, subagent);
            assert!(
                found.iter().all(|out| !out.contains("GP-050")),
                "on={} subagent={subagent} {command}: {found:?}",
                self.on
            );
        }
    }

    /// The would-refuse lines recorded so far.
    fn logged(&self) -> Vec<String> {
        let store = self
            .root
            .join("data/trusty-mpm/pm-guard-would-refuse.jsonl");
        std::fs::read_to_string(store)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// Typed kills of the shared server, and of its process (#10702).
const TYPED: &[&str] = &[
    "tmux kill-server",
    "TMUX_TMPDIR=/tmp/scratch-x tmux kill-server",
    "tmux -L default kill-server",
    "sh -c 'tmux kill-server'",
    "pkill -x tmux",
    "killall tmux",
    "kill $(tmux display-message -p '#{pid}')",
];

/// Script bodies that end the shared server.
const BODIES: &[&str] = &[
    "#!/bin/bash\ntmux kill-server\n",
    "#!/bin/bash\nT=$(mktemp -d)\nTMUX_TMPDIR=\"$T\" tmux kill-server\n",
    "#!/bin/bash\ntidy() { tmux kill-server 2>/dev/null; }\ntrap tidy EXIT\n",
    "#!/bin/bash\ntrap 'tmux kill-server' EXIT\n",
    // An unfinished private start elsewhere does not excuse the bare kill.
    "#!/bin/bash\nenv -u TMUX TMUX_TMPDIR=\"$T\" tmux new-session -d\ntmux kill-server\n",
    "#!/bin/bash\necho hi # it's a comment\nif true; then tmux -L default kill-server; fi\n",
    "#!/bin/bash\npkill -x tmux\n",
    "#!/bin/bash\nkillall -9 tmux\n",
    "#!/bin/bash\nkill $(tmux display-message -p '#{pid}')\n",
    "#!/bin/bash\nfor p in $(pgrep -x tmux); do kill \"$p\"; done\n",
    "#!/bin/bash\npid=$(pgrep -x tmux)\nkill -9 $pid\n",
    "#!/bin/bash\npgrep -x tmux | xargs kill\n",
];

#[test]
fn a_typed_shared_kill_is_refused_with_pm_guard_off() {
    let host = Host::new(false);
    for command in TYPED {
        host.assert_refused(command);
    }
}

#[test]
fn a_typed_shared_kill_gives_one_refusal_with_pm_guard_on() {
    let host = Host::new(true);
    for command in TYPED {
        host.assert_refused(command);
    }
}

/// Run every [`BODIES`] script by interpreter and through a second script.
fn assert_script_bodies_refused(host: &Host) {
    for body in BODIES {
        let path = host.script("k.sh", body);
        host.assert_refused(&format!("bash {path}"));
    }
    let inner = host.script("inner.sh", BODIES[0]);
    let outer = host.script("outer.sh", &format!("#!/bin/bash\nset -e\nbash {inner}\n"));
    host.assert_refused(&format!("bash {outer} > /tmp/out.txt 2>&1"));
}

#[test]
fn a_shared_kill_in_a_script_is_refused_with_pm_guard_off() {
    assert_script_bodies_refused(&Host::new(false));
}

#[test]
fn a_shared_kill_in_a_script_is_refused_with_pm_guard_on() {
    assert_script_bodies_refused(&Host::new(true));
}

/// The 2026-12-27 chain with its paths shortened: the Bash call names only the
/// wrapper, the wrapper runs `$S-mac.sh`, and that script's EXIT trap holds
/// the original kill line.
fn incident(host: &Host, kill: &str) -> String {
    host.script(
        "part3-mac.sh",
        &format!(
            "#!/bin/bash\nset -u\nexport PATH=/usr/bin:/bin:/usr/sbin:/sbin\n\
             B=$(mktemp -d /private/tmp/ts3m.XXXXXX) || exit 1     # short: a socket path's limit\n\
             mkdir -p \"$OUT\" \"$B/home\" \"$B/tmp\" \"$B/tmux\" && chmod 700 \"$B/tmux\" || exit 1\n\
             say() {{ printf '%s\\n' \"$*\"; }}\n\
             tidy() {{\n    [ -n \"$HAD_DIST\" ] || rm -rf \"$DIST\"\n    {kill}\n    \
             pkill -f -- \"$B/\"; sleep 1; pkill -9 -f -- \"$B/\"\n    \
             say \"processes left of this run: $(pgrep -f -- \"$B/\" | wc -l | tr -d ' ')\"\n    \
             rm -rf \"$B\"\n}}\n\
             trap stopped TERM INT HUP\ntrap tidy EXIT\n"
        ),
    );
    let prefix = host.root.join("s/part3");
    let wrapper = host.script(
        "all3.sh",
        &format!(
            "#!/bin/bash\nS={}\necho start\nbash $S-mac.sh 12:10 --dry-run; echo \"mac EXIT=$?\"\n",
            prefix.display()
        ),
    );
    format!("bash {wrapper} > /tmp/all3.out 2>&1")
}

#[test]
fn the_incident_chain_is_refused_with_pm_guard_off_and_on() {
    for on in [false, true] {
        let host = Host::new(on);
        let command = incident(&host, "TMUX_TMPDIR=$B/tmux tmux kill-server 2>/dev/null");
        host.assert_refused(&command);
    }
}

#[test]
fn the_incident_chain_with_the_accepted_form_runs() {
    for on in [false, true] {
        let host = Host::new(on);
        for kill in [
            "env -u TMUX -u TMUX_PANE tmux -S \"$B/tmux/s\" kill-server 2>/dev/null",
            "find \"$B/tmux\" -type s -exec env -u TMUX -u TMUX_PANE tmux -S {} kill-server \\;",
        ] {
            let command = incident(&host, kill);
            host.assert_runs(&command);
        }
    }
}

/// A private server stays allowed, typed and in a script, on and off.
#[test]
fn a_private_server_kill_runs_typed_and_in_a_script() {
    for on in [false, true] {
        let host = Host::new(on);
        let dir = host.root.join("p").display().to_string();
        for kill in [
            format!("tmux -S {dir}/s kill-server"),
            "tmux -L mine-1 kill-server".to_string(),
            format!("env -u TMUX TMUX_TMPDIR={dir} tmux kill-server"),
            "kill $(tmux -L mine-1 display-message -p '#{pid}')".to_string(),
        ] {
            host.assert_runs(&kill);
            let path = host.script("p.sh", &format!("#!/bin/bash\n{kill}\n"));
            host.assert_runs(&format!("bash {path}"));
        }
        // Forms a script holds that the rule cannot show to be the shared server.
        for body in [
            "B=$(mktemp -d)\ntmux -S \"$B/sock\" kill-server\n",
            "B=$(mktemp -d)\nenv -u TMUX TMUX_TMPDIR=\"$B\" tmux kill-server\n",
            "B=$(mktemp -d)\nunset TMUX\nexport TMUX_TMPDIR=\"$B\"\ntmux kill-server\n",
            "B=$(mktemp -d)\nfind \"$B\" -type s -exec env -u TMUX tmux -S {} kill-server \\;\n",
            "tmux() { command tmux -S \"$SOCK\" \"$@\"; }\ntmux kill-server\n",
            "kill \"$TMUX_PID\"\n",
            "kill -TERM \"$(cat \"$B/tmux.pid\")\"\n",
            "pkill -f \"$B/tmux\"\n",
            "cat <<'EOF'\nThis will kill tmux sessions: tmux kill-server\nEOF\n",
            "# tmux kill-server\necho \"never run tmux kill-server\"\n",
        ] {
            let path = host.script("q.sh", &format!("#!/bin/bash\n{body}"));
            host.assert_runs(&format!("bash {path}"));
        }
        // The caller removed `TMUX` and moved the socket folder.
        let path = host.script("r.sh", "#!/bin/bash\ntmux kill-server\n");
        host.assert_runs(&format!("env -u TMUX TMUX_TMPDIR={dir} bash {path}"));
    }
}

/// The ruling covers the server, not its sessions: a session kill is refused
/// typed with the guard on, as before, and nowhere else.
#[test]
fn a_session_kill_is_refused_only_typed_with_pm_guard_on() {
    let (off, on) = (Host::new(false), Host::new(true));
    for command in ["tmux kill-session -a", "tmux kill-session -t tm-work"] {
        assert!(off.refusals(command, false).is_empty(), "off: {command}");
        assert!(off.refusals(command, true).is_empty(), "off: {command}");
        let found = on.refusals(command, false);
        assert_eq!(found.len(), 1, "on: {command}: {found:?}");
        for host in [&off, &on] {
            let path = host.script("e.sh", &format!("#!/bin/bash\n{command}\n"));
            host.assert_runs(&format!("bash {path}"));
        }
    }
    // A session kill ahead of a server kill does not hide it.
    for host in [&off, &on] {
        host.assert_refused("tmux kill-session -t tm-work; tmux kill-server");
    }
}

/// Every other pm-guard rule stays off with the setting off: each command is
/// refused by `--pm-guard` and passes the hook that is left.
#[test]
fn no_other_pm_guard_rule_runs_with_pm_guard_off() {
    let off = Host::new(false);
    for (command, subagent) in [
        ("git push --force origin main", false),
        ("diskutil eraseDisk APFS X disk4", false),
        ("tm fleet relaunch", false),
        ("pkill -f trusty-search", true),
    ] {
        let guarded = off.hook("--pm-guard", command, subagent);
        assert!(guarded.contains("\"deny\""), "control: {command}");
        let found = off.refusals(command, subagent);
        assert!(found.is_empty(), "{command}: {found:?}");
    }
}

/// A script the rule cannot read runs, and leaves a would-refuse line that
/// names the rule and the cause.
#[test]
fn a_script_the_rule_cannot_judge_is_logged_with_pm_guard_off() {
    let host = Host::new(false);
    let big = host.script("big.sh", &"echo filler\n".repeat(30_000));
    let missing = host.root.join("s/none.sh").display().to_string();
    let mut chain = host.script("d9.sh", "#!/bin/bash\ntrue\n");
    for n in (0..9).rev() {
        chain = host.script(&format!("d{n}.sh"), &format!("#!/bin/bash\nbash {chain}\n"));
    }
    for (path, cause) in [
        (big, "256 KiB"),
        (missing, "does not exist"),
        (chain, "nested"),
    ] {
        let before = host.logged().len();
        let found = host.refusals(&format!("bash {path}"), false);
        assert!(found.is_empty(), "{path}: {found:?}");
        let lines = host.logged();
        assert_eq!(lines.len(), before + 1, "{path}: {lines:?}");
        let last = lines.last().map_or("", String::as_str);
        assert!(
            last.contains("tmux-kill-server:would-refuse") && last.contains(cause),
            "{path}: {last}"
        );
    }
}

/// The refusal says that the setting does not lift it.
#[test]
fn the_refusal_names_no_switch() {
    let host = Host::new(false);
    let path = host.script("k.sh", BODIES[0]);
    for command in ["tmux kill-server".to_string(), format!("bash {path}")] {
        let found = host.refusals(&command, false);
        assert_eq!(found.len(), 1, "{command}");
        assert!(found[0].contains("does not turn"), "{command}: {found:?}");
    }
}

/// This repository's scripts that stop their own tmux servers still run.
#[test]
fn the_repository_scripts_are_not_refused() {
    let repo = std::fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("repo root");
    let (off, on) = (Host::new(false), Host::new(true));
    for script in [
        "scripts/release-gate.sh",
        "scripts/live_check_11786_unlock.sh",
        "scripts/sandbox_daemon.sh",
        "scripts/sandbox_daemon_selftest.sh",
        "crates/trusty-mpm/src/assets/architect/scripts/fleet-restart.sh",
    ] {
        let path = repo.join(script);
        assert!(path.is_file(), "{script}");
        // A copy is judged on its text, not trusted by its place in the repository.
        let body = std::fs::read_to_string(&path).expect("read script");
        for host in [&off, &on] {
            let copy = host.script("copy.sh", &body);
            host.assert_runs(&format!("bash {}", path.display()));
            host.assert_runs(&format!("bash {copy}"));
        }
    }
}
