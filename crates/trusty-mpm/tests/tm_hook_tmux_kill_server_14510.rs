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

    /// Assert a refusal that names `policy`, for both callers: for a call that
    /// an earlier rule also refuses.
    fn assert_refused_by(&self, policy: &str, command: &str) {
        for subagent in CALLERS {
            let found = self.refusals(command, subagent);
            assert!(
                found.iter().any(|out| out.contains(policy)),
                "on={} subagent={subagent} {command}: no {policy}: {found:?}",
                self.on
            );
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
    "tmux kill-session -a",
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
    "#!/bin/bash\ntidy() { tmux kill-session -a 2>/dev/null; }\ntrap tidy EXIT\n",
    "#!/bin/bash\ntrap 'tmux kill-session -a' EXIT\n",
];

/// The spellings of the command that ends every other session: each option
/// order, a joined option, an attached target, a short command name.
const ALL_OTHERS: &[&str] = &[
    "tmux kill-session -a",
    "tmux kill-session -aC",
    "tmux kill-session -Ca",
    "tmux kill-session -C -a",
    "tmux kill-session -a -t =keep",
    "tmux kill-session -t =keep -a",
    "tmux kill-session -t=keep -a",
    "tmux kill-session -a -t=keep",
    "tmux kill-session -at =keep",
    "tmux kill-session -at=keep",
    "tmux kill-session -aCt =keep",
    "tmux kill-session -t \"$S\" -a",
    "tmux kill-session -t\"$S\" -a",
    "tmux kill-session -at\"$S\"",
    "tmux kill-session -a -t $(tmux display-message -p '#S')",
    "tmux kill-session -t $(tmux display-message -p '#S') -a",
    "tmux kill-session -t \"$(tmux display-message -p '#S')\" -a",
    "tmux kill-session -t `tmux display-message -p '#S'` -a",
    // The target from a substitution that holds shell syntax of its own.
    "tmux kill-session -t $(tmux ls -F '#S' | head -1) -a",
    "tmux kill-session -a -t $(tmux ls -F '#S' | head -1)",
    "tmux kill-session -at $(tmux ls | head -1)",
    "tmux kill-session -t=$(tmux ls -F '#S' | head -1) -a",
    "tmux kill-session -t $(tmux ls -F '#S') -a",
    "tmux kill-session -a -t $(tmux ls -F '#S' 2>/dev/null)",
    "tmux kill-session -t $(tmux ls 2>/dev/null) -a",
    "tmux kill-session -t $(cd /tmp; tmux ls) -a",
    "tmux kill-session -a -t $(cd /tmp; tmux ls -F '#S')",
    "tmux kill-session -t $(tmux ls && true || true) -a",
    "tmux kill-session -t $(tmux ls | grep -v ')') -a",
    "tmux kill-session -t $(case x in x) tmux ls | head -1;; esac) -a",
    "tmux kill-session -t $(echo $(tmux ls | head -1)) -a",
    "tmux kill-session -t \"$(tmux ls | awk \"{print}\")\" -a",
    "tmux kill-session -t `tmux ls -F '#S' | head -1` -a",
    "tmux kill-session -a -t `tmux ls -F '#S' | head -1`",
    "tmux kill-session -t `cd /tmp; tmux ls 2>/dev/null` -a",
    "sh -c 'tmux kill-session -t $(tmux ls | head -1) -a'",
    "x=$(tmux kill-session -t $(tmux ls | head -1) -a)",
    "tmux kill-sessio -a",
    "tmux kill-ses -a",
    "tmux kill-ses -t =keep -a",
    "tmux kill-session \\\n  -a",
    "tmux list-sessions \\; kill-session -a",
    "tmux -L default kill-session -a",
    "TMUX_TMPDIR=/tmp/scratch-x tmux kill-session -a",
    "env -u TMUX tmux kill-session -a",
    "sh -c 'tmux kill-session -a'",
    "eval tmux kill-session -a",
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

/// #14510: the end of all other sessions is refused where the
/// end of the server is, in every spelling tmux takes. A failure lists every
/// form that passed.
#[test]
fn tmux_kill_server_refuses_the_end_of_all_other_sessions() {
    let mut passed = Vec::new();
    for on in [false, true] {
        let host = Host::new(on);
        for form in ALL_OTHERS {
            let path = host.script("a.sh", &format!("#!/bin/bash\n{form}\n"));
            for (place, command) in [
                ("typed", form.to_string()),
                ("in a script", format!("bash {path}")),
            ] {
                for subagent in CALLERS {
                    let found = host.refusals(&command, subagent);
                    if !(found.len() == 1 && found[0].contains("GP-050")) {
                        passed.push(format!("on={on} subagent={subagent} {place}: {form}"));
                    }
                }
            }
        }
    }
    assert!(passed.is_empty(), "not refused:\n{}", passed.join("\n"));
}

/// A script that another script runs is read too.
#[test]
fn tmux_kill_server_refuses_the_end_of_all_other_sessions_two_scripts_down() {
    for on in [false, true] {
        let host = Host::new(on);
        let inner = host.script("inner.sh", "#!/bin/bash\ntmux kill-session -a\n");
        let outer = host.script("outer.sh", &format!("#!/bin/bash\nbash {inner}\n"));
        host.assert_refused(&format!("bash {outer}"));
    }
}

/// The refusal names the command and the way to end one session.
#[test]
fn tmux_kill_server_refusal_of_all_other_sessions_says_what_to_do() {
    for on in [false, true] {
        let host = Host::new(on);
        let path = host.script("k.sh", "#!/bin/bash\ntmux kill-session -a\n");
        for command in ["tmux kill-session -a".to_string(), format!("bash {path}")] {
            let found = host.refusals(&command, false);
            assert_eq!(found.len(), 1, "on={on} {command}: {found:?}");
            for part in [
                "`tmux kill-session -a`, which ends every other session",
                "`tmux kill-session -t =<name>`",
            ] {
                assert!(found[0].contains(part), "on={on} {command}: {found:?}");
            }
        }
    }
}

/// One named session, a private server, and text about the command.
#[test]
fn tmux_kill_server_allows_one_session_a_private_server_and_text() {
    for on in [false, true] {
        let host = Host::new(on);
        let dir = host.root.join("p").display().to_string();
        for command in [
            "tmux kill-session -t =one-name".to_string(),
            "tmux kill-session -t=one-name".to_string(),
            // An attached target with an `a` in it is no `-a`.
            "tmux kill-session -t=alpha".to_string(),
            format!("tmux -S {dir}/s kill-session -a"),
            format!("tmux -S {dir}/s kill-session -t =keep -a"),
            "tmux -L mine-1 kill-session -a".to_string(),
            "tmux -L mine-1 kill-session -t \"$S\" -a".to_string(),
            format!("env -u TMUX TMUX_TMPDIR={dir} tmux kill-session -a"),
            "echo 'tmux kill-session -a'".to_string(),
            "grep -rn 'kill-session -a' notes.md".to_string(),
            "git commit -m 'docs: tmux kill-session -a is refused'".to_string(),
            // Outside the rule.
            "tmux kill-window -a -t =work:1".to_string(),
            "tmux kill-pane -a -t %1".to_string(),
        ] {
            host.assert_runs(&command);
            let path = host.script("r.sh", &format!("#!/bin/bash\n{command}\n"));
            host.assert_runs(&format!("bash {path}"));
        }
        // A socket the rule cannot place is only logged in a script.
        let body = "B=$(mktemp -d)\ntmux -S \"$B/sock\" kill-session -a";
        let path = host.script("q.sh", &format!("#!/bin/bash\n{body}\n"));
        host.assert_runs(&format!("bash {path}"));
    }
}

/// A kill of one session keeps its verdict when the substitution that names it
/// holds an `-a`, and text about the command stays text beside a substitution.
#[test]
fn tmux_kill_server_reads_no_option_out_of_a_substitution() {
    let (off, on) = (Host::new(false), Host::new(true));
    for command in [
        "tmux kill-session -t $(ls -a | head -1)",
        "tmux kill-session -t $(ls -a)",
        "tmux kill-session -t `ls -a | head -1`",
        "tmux kill-session -t $(tmux ls -F '#S' | head -1); ls -a",
    ] {
        // Typed with the guard on, #10665 refuses an expanded target.
        off.assert_runs(command);
        for host in [&off, &on] {
            let path = host.script("one.sh", &format!("#!/bin/bash\n{command}\n"));
            host.assert_runs(&format!("bash {path}"));
        }
    }
    for host in [&off, &on] {
        for command in [
            "echo \"$(date | head -1): tmux kill-session -t x -a\"",
            "git commit -m 'never run tmux kill-session -t $(tmux ls | head -1) -a'",
            "grep -n 'kill-session -a' $(ls | head -1)",
            "tmux -L mine-1 kill-session -t $(tmux ls | head -1) -a",
            "true # tmux kill-session -t $(tmux ls | head -1) -a",
        ] {
            host.assert_runs(command);
        }
    }
}

/// What a substitution in the target runs is judged on its own.
#[test]
fn tmux_kill_server_judges_what_a_target_substitution_runs() {
    for on in [false, true] {
        let host = Host::new(on);
        for command in [
            "tmux kill-session -t $(tmux kill-server) -a",
            "tmux -L mine-1 kill-session -t $(tmux kill-server) -a",
            "tmux -L mine-1 kill-session -t $(tmux kill-session -a) -a",
            "echo $(tmux kill-session -a)",
        ] {
            host.assert_refused(command);
        }
    }
}

/// The rule covers the server and all other sessions at once: a kill of a
/// named session is refused typed with the guard on, as before, and nowhere
/// else.
#[test]
fn a_session_kill_is_refused_only_typed_with_pm_guard_on() {
    let (off, on) = (Host::new(false), Host::new(true));
    for command in ["tmux kill-session", "tmux kill-session -t tm-work"] {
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

/// Assert that each body of `runs`, as a script, runs, and that each of
/// `refused` is refused, with the guard off and on.
fn assert_bodies(runs: &[&str], refused: &[&str]) {
    for on in [false, true] {
        let host = Host::new(on);
        for body in runs {
            let path = host.script("r.sh", &format!("#!/bin/bash\n{body}\n"));
            eprintln!("runs: {body}");
            host.assert_runs(&format!("bash {path}"));
        }
        for body in refused {
            let path = host.script("k.sh", &format!("#!/bin/bash\n{body}\n"));
            eprintln!("refused: {body}");
            host.assert_refused(&format!("bash {path}"));
        }
    }
}

/// A `NAME=value` word before the program is not the program, whatever its
/// value ends in.
#[test]
fn an_assignment_is_never_the_program() {
    assert_bodies(
        &[
            "B=$(mktemp -d)\nenv -u TMUX TMUX_TMPDIR=\"$B/tmux\" tmux kill-server",
            "B=$(mktemp -d)\nenv -i TMUX_TMPDIR=\"$B/tmux\" tmux kill-server",
            "B=$(mktemp -d)\nenv -u TMUX LOG=\"$B/tmux\" TMUX_TMPDIR=\"$B\" tmux kill-server",
            "B=$(mktemp -d)\nTMUX= TMUX_TMPDIR=\"$B/env\" tmux kill-server",
            "B=$(mktemp -d)\nunset TMUX\nTMUX_TMPDIR=\"$B/tmux\" tmux kill-server",
            "B=$(mktemp -d)\ntrap 'env -u TMUX TMUX_TMPDIR=\"$B/tmux\" tmux kill-server' EXIT",
            "HELPER=/opt/bin/pkill tmux new-session -d",
        ],
        &[
            "B=$(mktemp -d)\nTMUX_TMPDIR=\"$B/tmux\" tmux kill-server",
            "B=$(mktemp -d)\nenv -u TMUX LOG=\"$B/tmux\" tmux kill-server",
            "B=$(mktemp -d)\nenv -u TMUX TMUX_TMPDIR=\"$B/tmux\" true\ntmux kill-server",
            "HELPER=/opt/bin/tmux pkill -x tmux",
        ],
    );
}

/// Text that a command stores or sends is data; the same words that the shell
/// runs are refused.
#[test]
fn prose_about_the_kill_is_data() {
    for on in [false, true] {
        let host = Host::new(on);
        for command in [
            "git commit -F - <<'EOF'\nfix: a script ended the server\n\n\
             kill the tmux server only by its socket\npkill -x tmux is refused\nEOF",
            "git commit -m \"$(cat <<'EOF'\nfix: it's refused\n\npkill -x tmux; killall tmux\nEOF\n)\"",
            "gh pr create --title t --body \"$(cat <<'EOF'\nNever run `pkill -x tmux`.\nEOF\n)\"",
            "gh issue comment 1 --body-file - <<'EOF'\nkill the tmux server\ntmux kill-server\nEOF",
            "cat > notes.md <<'EOF'\npkill -x tmux ended the server\nEOF",
            "cat <<'EOF' | tee notes.md\nkillall tmux ended the server\nEOF",
            "cat > notes.md <<'EOF'\npkill -x tmux ended it\nEOF\nbash scripts/none.sh notes.md",
            "git commit -m 'docs: `pkill -x tmux` is refused'",
            "git commit -m \"docs: the rule\npkill -x tmux is refused\"",
            "gh pr create --title t --body 'Do not run $(pkill -x tmux) or tmux kill-server'",
            "gh pr comment 1 --body-file - <<'EOF'\nthe tmux server\nEOF\ncat pids | xargs kill",
            "kill \"$PID\" # not the tmux server",
        ] {
            host.assert_runs(command);
        }
        for command in [
            "bash <<'EOF'\npkill -x tmux\nEOF",
            "cat <<'EOF' | sh\npkill -x tmux\nEOF",
            "bash -c \"$(cat <<'EOF'\npkill -x tmux\nEOF\n)\"",
            "eval \"$(cat <<'EOF'\nkillall tmux\nEOF\n)\"",
            "git commit -F - <<EOF\ndocs: `pkill -x tmux` is refused\nEOF",
            "git commit -m \"docs: `pkill -x tmux` is refused\"",
            "git commit -m \"docs: $(tmux kill-server) is refused\"",
            "cat > notes.md <<'EOF'\nthe tmux server\nEOF\npkill -x tmux",
            "git commit -m 'about tmux' && killall tmux",
            "# a note\npkill -x tmux # the server",
        ] {
            host.assert_refused(command);
        }
    }
}

/// The kill of the server, the signal to its process, and the end of every
/// other session on it.
const KILLS: [&str; 3] = ["tmux kill-server", "pkill -x tmux", "tmux kill-session -a"];

/// A script that one call writes and runs is judged by its text in the call.
#[test]
fn a_script_the_call_writes_and_runs_is_refused() {
    for on in [false, true] {
        let host = Host::new(on);
        let dir = host.root.join("s").display().to_string();
        for kill in KILLS {
            let body = format!("<<'EOF'\n{kill}\nEOF\n");
            for command in [
                format!("cat > k.sh {body}bash k.sh"),
                format!("cat >> k.sh {body}bash -x ./k.sh now"),
                format!("tee k.sh {body}sh k.sh"),
                format!("cat > k.sh {body}chmod +x k.sh && ./k.sh"),
                format!("cat > {dir}/k.sh {body}cd {dir} && . ./k.sh"),
                format!("cat > {dir}/k.sh {body}source {dir}/k.sh"),
                format!("F={dir}/k.sh\ncat > \"$F\" {body}bash \"${{F}}\""),
                format!("cat > notes.md {body}bash notes.md"),
            ] {
                host.assert_refused(&command);
            }
            // #12322 refuses the write to an unknown path first, in the egress
            // hook; pm-guard asks the kill rule first.
            host.assert_refused_by(
                if on { "GP-050" } else { "GP-006" },
                &format!("cat > \"$F\" {body}source \"${{F}}\""),
            );
        }
        // The signal forms #10702 refused before.
        for command in [
            "x=$(cat <<'EOF'\npkill -x tmux\nEOF\n)\neval \"$x\"",
            "{ cat <<'EOF'\npkill -x tmux\nEOF\n} > k.sh; sh k.sh",
        ] {
            host.assert_refused(command);
        }
        // With pm-guard on, its upload rule refuses `ssh` with a body first.
        host.assert_refused_by(
            if on { "GP-010" } else { "GP-050" },
            "ssh localhost <<'EOF'\npkill -x tmux\nEOF",
        );
    }
}

/// Text the call stores and does not run is data.
#[test]
fn a_document_the_call_does_not_run_is_allowed() {
    for on in [false, true] {
        let host = Host::new(on);
        for kill in KILLS {
            let body = format!("<<'EOF'\n{kill}\nEOF\n");
            for command in [
                format!("cat > k.sh {body}git add k.sh"),
                format!("cat > notes.md {body}bash scripts/none.sh notes.md"),
                format!("cat > notes.md {body}gh pr create --title t --body-file notes.md"),
                format!("F=$(mktemp)\ncat > \"$F\" {body}gh issue comment 1 --body-file \"$F\""),
                format!("BODY=$(cat {body})\ngh pr create --title t --body \"$BODY\""),
                format!("cd /tmp && git commit -F - {body}bash scripts/none.sh"),
            ] {
                host.assert_runs(&command);
            }
        }
        host.assert_runs("cat > k.sh <<'EOF'\ntmux -S /var/x/s kill-server\nEOF\nbash k.sh");
    }
}

/// One call that writes `body` to a script and runs it, in both spellings.
fn written_and_run(body: &str) -> [String; 2] {
    let write = format!("cat > k.sh <<'EOF'\n{body}\nEOF\n");
    [
        format!("{write}bash k.sh"),
        format!("{write}chmod +x k.sh && ./k.sh"),
    ]
}

/// A script the call writes and runs is refused also when it finds the shared
/// server's process indirectly.
#[test]
fn tmux_kill_server_refuses_a_written_script_that_finds_the_server_indirectly() {
    for on in [false, true] {
        let host = Host::new(on);
        for body in [
            "pids=$(pgrep -x tmux)\nfor p in $pids; do kill \"$p\"; done",
            "pids=($(pgrep -x tmux))\nfor p in \"${pids[@]}\"; do kill \"$p\"; done",
            "kill $(pgrep -u \"$USER\" -x tmux)",
            "pkill -f \"tmux new-session\"",
            "pkill -f /opt/homebrew/bin/tmux",
            "bash -c 'sleep 1; pkill -x tmux'",
            "ps ax | grep tmux | grep server | awk '{print $1}' | xargs kill",
        ] {
            for call in written_and_run(body) {
                host.assert_refused(&call);
            }
        }
    }
}

/// Named limit: a script the call writes and runs may not end even its own
/// private server by process id or pattern. Written in one call and run in
/// the next, it runs.
#[test]
fn tmux_kill_server_private_kill_by_process_needs_a_script_on_disk() {
    for on in [false, true] {
        let host = Host::new(on);
        for body in [
            "S=$(mktemp -d)/s\ntmux -S \"$S\" new-session -d\n\
             kill \"$(tmux -S \"$S\" display-message -p '#{pid}')\"",
            "B=$(mktemp -d)\ntmux -S \"$B/s\" new-session -d\npkill -f \"tmux -S $B/s\"",
        ] {
            for call in written_and_run(body) {
                host.assert_refused(&call); // named limit
            }
            // The workaround: the script is on disk before the call.
            let path = host.script("k.sh", &format!("#!/bin/bash\n{body}\n"));
            host.assert_runs(&format!("bash {path}"));
        }
        for body in [
            "kill \"$(tmux display-message -p '#{pid}')\"",
            "B=$(mktemp -d)\npkill -f \"tmux -S $B/s\"\npkill -f tmux",
        ] {
            for call in written_and_run(body) {
                host.assert_refused(&call);
            }
        }
    }
}

/// A scoped title in front of a here-document message is quoted text, not
/// shell syntax; a program outside the quotes still reads the body.
#[test]
fn tmux_kill_server_reads_a_message_behind_a_scoped_title_as_data() {
    for on in [false, true] {
        let host = Host::new(on);
        for kill in KILLS {
            let body = format!("<<'EOF'\n{kill}\nEOF\n");
            for command in [
                format!("gh pr create --title \"fix(scope): a title\" --body \"$(cat {body})\""),
                format!("git commit -m \"fix(scope): a title\" -m \"$(cat {body})\""),
                format!("git commit -m 'fix(scope): one; two & three' -m \"$(cat {body})\""),
            ] {
                host.assert_runs(&command);
            }
        }
        let body = "<<'EOF'\npkill -x tmux\nEOF\n";
        for command in [
            format!("git commit -m \"fix(scope): a title\"; python3 - {body}"),
            format!("git commit -m \"fix(scope): a title\" -m \"$(python3 - {body})\""),
            format!("echo \"fix(scope): a title\" && eval \"$(cat {body})\""),
            format!("echo \"fix(scope): a title\" && bash -c \"$(cat {body})\""),
        ] {
            host.assert_refused(&command);
        }
    }
}

/// A stored script that cannot be matched to what the call runs is logged.
#[test]
fn a_stored_script_run_under_another_name_is_logged() {
    for on in [false, true] {
        let host = Host::new(on);
        for kill in KILLS {
            let before = host.logged().len();
            host.assert_runs(&format!(
                "cat > k.sh <<'EOF'\n{kill}\nEOF\nmv k.sh j.sh && chmod +x j.sh && ./j.sh"
            ));
            assert!(host.logged().len() > before, "on={on} {kill}");
        }
    }
}

/// A substitution is read whole, its pipes and newlines included.
#[test]
fn a_kill_fed_by_an_unquoted_substitution_is_refused() {
    for on in [false, true] {
        let host = Host::new(on);
        for command in [
            "for p in $(ps ax | grep tmux | awk '{print $1}'); do kill $p; done",
            "p=$(ps ax | grep tmux | awk '{print $1}')\nkill $p",
            "p=$(ps ax | grep tmux | awk '{print $1}'); kill -9 \"$p\"",
        ] {
            host.assert_refused(command);
        }
        // #12199, a rule of pm-guard only.
        let found = host.hook("--pm-guard", "echo $(true\npkill -x make)", true);
        assert!(found.contains("#12199"), "on={on}: {found}");
    }
}

/// A process pattern that names a private `-L` or `-S` server reaches that
/// server only, also as one quoted word.
#[test]
fn a_quoted_pattern_of_a_private_server_is_private() {
    assert_bodies(
        &[
            "pgrep -f \"tmux -L mine\" | xargs kill",
            "pgrep -f 'tmux -S /var/x/s' | xargs kill",
            "pgrep -f 'tmux .*-L mine' | xargs kill",
            "ps ax | grep 'tmux -L mine' | grep -v grep | awk '{print $1}' | xargs kill",
            "ps ax | grep tmux | grep -e '-L mine' | awk '{print $1}' | xargs kill",
            "kill $(pgrep -f 'tmux -L mine')",
            "p=$(pgrep -f \"tmux -L mine\")\nkill $p",
            "for p in $(pgrep -f 'tmux -Lmine'); do kill \"$p\"; done",
            "pkill -f 'tmux -Lmine'",
        ],
        &[
            "pgrep -f \"tmux -L default\" | xargs kill",
            "pgrep -f 'tmux -L default$' | xargs kill",
            "pgrep -f 'tmux -Ldefault' | xargs kill",
            "pgrep -f 'tmux|tmux -L mine' | xargs kill",
            "ps ax | grep tmux | grep -v grep | awk '{print $1}' | xargs kill",
            "kill $(pgrep -f tmux)",
        ],
    );
    for on in [false, true] {
        let host = Host::new(on);
        for command in [
            "pgrep -f \"tmux -L mine\" | xargs kill",
            "kill $(pgrep -f 'tmux -Lmine')",
        ] {
            host.assert_runs(command);
        }
        for command in [
            "pgrep -f \"tmux -L default\" | xargs kill",
            "kill $(pgrep -f 'tmux -Ldefault')",
        ] {
            host.assert_refused(command);
        }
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
