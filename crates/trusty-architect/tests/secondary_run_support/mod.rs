//! #13886: an invented users directory with hand-written run records, and the
//! real guard binary run on them as Claude Code would.
//!
//! Why: the hooks must be tested against the file format, not against the
//! library that writes it.
//! What: [`World`] is a temporary folder; users `zz` and `yy` are synthetic.
//! Test: used by `tests/secondary_run_*.rs`.
#![allow(dead_code)]

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use trusty_architect::secondary::run::answer;

pub const GUARD: &str = env!("CARGO_BIN_EXE_trusty-architect-secondary-guard");
pub const FACTS: &str = "room Heron-7\n";
pub const FACTS_SHA: &str = "5a1a2e6ce64be20c6338810396f6d322113b2f28afed1f114a209365ebae752f";
/// The whole output of every denied call.
pub const DENY: &str = "{\"hookSpecificOutput\": {\"hookEventName\": \"PreToolUse\", \"permissionDecision\": \"deny\", \"permissionDecisionReason\": \"This call is not available. Use only the files named in your instructions.\"}}\n";
pub const SESSION: &str = "11111111-2222-4333-8444-555555555555";

pub struct World {
    _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub users: PathBuf,
}

/// What the hook program did.
#[derive(Debug, PartialEq, Eq)]
pub struct Ran {
    pub code: Option<i32>,
    pub out: String,
    pub err: String,
}

impl Ran {
    #[track_caller]
    pub fn allowed(&self) {
        assert_eq!((self.code, self.out.as_str()), (Some(0), ""), "{self:?}");
    }
    #[track_caller]
    pub fn denied(&self) {
        let deny = self.out.contains(r#""permissionDecision": "deny""#);
        assert!(self.code == Some(0) && deny, "{self:?}");
    }
}

pub fn chmod(p: &Path, mode: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
}

pub fn mode(p: &Path) -> u32 {
    std::fs::symlink_metadata(p).unwrap().permissions().mode() & 0o777
}

fn folder(p: &Path) {
    std::fs::create_dir_all(p).unwrap();
    chmod(p, 0o700);
}

/// A time as the record writes it, `secs` from now.
pub fn at(secs: i64) -> String {
    (chrono::Utc::now() + chrono::TimeDelta::seconds(secs))
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

pub fn user(name: &str, sender: &str, space: &str) -> Value {
    json!({"name": name, "status": "active", "sessions": [], "classes": [],
        "channels": [{"kind": "g", "id": space}], "sender_id": sender})
}

pub fn registry(users: &[Value]) -> Value {
    json!({"version": 1, "enabled": true, "users": users})
}

pub fn read_call(path: &str) -> Value {
    json!({"hook_event_name": "PreToolUse", "session_id": SESSION, "tool_use_id": "toolu_1",
        "tool_name": "Read", "tool_input": {"file_path": path}})
}

pub fn rows(p: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(p).unwrap_or_default();
    text.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

impl World {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let users = root.join("users");
        folder(&users);
        folder(&users.join("runs"));
        folder(&root.join("work"));
        let w = Self {
            _tmp: tmp,
            root,
            users,
        };
        w.put_registry(&registry(&[
            user("zz", "users/zz-1", "sp"),
            user("yy", "users/yy-1", "sp2"),
        ]));
        w
    }

    pub fn put_registry(&self, v: &Value) {
        std::fs::write(self.users.join("registry.json"), v.to_string()).unwrap();
    }

    /// The folder of the record.
    pub fn state(&self, id: &str) -> PathBuf {
        self.users.join("runs").join(id)
    }

    /// The run folder.
    pub fn work(&self, id: &str) -> PathBuf {
        self.root.join("work").join(id)
    }

    /// The one file of the run folder.
    pub fn facts(&self, id: &str) -> String {
        format!("{}/facts.txt", self.work(id).display())
    }

    /// A valid record in state `running` for user `zz`.
    pub fn record(&self, id: &str) -> Value {
        json!({"version": 1, "request_id": id, "user": "zz", "sender_id": "users/zz-1",
            "channel": "g", "space": "sp", "received": at(-5), "expires": at(500),
            "state": "running", "session_id": SESSION, "run_dir": self.work(id),
            "source_dir": self.state(id).join("files"),
            "files": [{"name": "facts.txt", "sha256": FACTS_SHA}],
            "changed": at(-5), "why": []})
    }

    pub fn put_record(&self, id: &str, v: &Value) {
        let p = self.state(id).join("run.json");
        std::fs::write(&p, v.to_string()).unwrap();
        chmod(&p, 0o600);
    }

    /// A running record with its source file and an empty run folder.
    pub fn prepared(&self, id: &str) {
        folder(&self.state(id));
        folder(&self.state(id).join("files"));
        folder(&self.work(id));
        std::fs::write(self.state(id).join("files/facts.txt"), FACTS).unwrap();
        std::fs::write(self.state(id).join("guard.jsonl"), "").unwrap();
        chmod(&self.state(id).join("guard.jsonl"), 0o600);
        self.put_record(id, &self.record(id));
    }

    /// [`World::prepared`], with the file in the run folder.
    pub fn running(&self, id: &str) {
        self.prepared(id);
        std::fs::write(self.facts(id), FACTS).unwrap();
        chmod(Path::new(&self.facts(id)), 0o400);
    }

    /// [`World::running`] with one field of the record changed.
    pub fn running_with(&self, id: &str, key: &str, v: Value) {
        self.running(id);
        let mut rec = self.record(id);
        rec[key] = v;
        self.put_record(id, &rec);
    }

    pub fn hook(&self, verb: &str, id: &str, input: &str) -> Ran {
        self.hook_with(&[], verb, id, input)
    }

    /// [`World::hook`] with these environment variables and no others.
    pub fn hook_with(&self, env: &[(&str, &str)], verb: &str, id: &str, input: &str) -> Ran {
        let users = self.users.to_str().unwrap();
        self.program_with(env, &[verb, "--users", users, "--request", id], input)
    }

    /// The running program, its three streams piped.
    pub fn spawn(&self, env: &[(&str, &str)], args: &[&str]) -> Child {
        Command::new(GUARD)
            .args(args)
            .current_dir(&self.root)
            .env_clear()
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    pub fn program(&self, args: &[&str], input: &str) -> Ran {
        self.program_with(&[], args, input)
    }

    pub fn program_with(&self, env: &[(&str, &str)], args: &[&str], input: &str) -> Ran {
        let mut child = self.spawn(env, args);
        // A program that ends without reading closes the pipe.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        Ran {
            code: out.status.code(),
            out: String::from_utf8(out.stdout).unwrap(),
            err: String::from_utf8(out.stderr).unwrap(),
        }
    }

    /// The library's answer, with more time than the program has.
    pub fn ask(&self, verb: &str, id: &str, input: &str) -> Ran {
        let users = self.users.to_str().unwrap();
        let args = [verb, "--users", users, "--request", id].map(str::to_owned);
        let input = input.as_bytes().to_vec();
        let out = answer(&args, move || input, Duration::from_secs(120)).unwrap();
        Ran {
            code: Some(out.code),
            out: out.stdout,
            err: out.stderr,
        }
    }

    pub fn tool(&self, id: &str, call: &Value) -> Ran {
        self.ask("run-tool", id, &call.to_string())
    }

    /// `Read` of the run's own file.
    pub fn read(&self, id: &str) -> Ran {
        self.tool(id, &read_call(&self.facts(id)))
    }

    pub fn guard_rows(&self, id: &str) -> Vec<Value> {
        rows(&self.state(id).join("guard.jsonl"))
    }

    pub fn audit_rows(&self) -> Vec<Value> {
        rows(&self.users.join("audit.jsonl"))
    }

    /// The code of the run's last row.
    pub fn last_code(&self, id: &str) -> String {
        let rows = self.guard_rows(id);
        let code = rows.last().and_then(|r| r["code"].as_str());
        code.unwrap_or_default().to_owned()
    }
}
