//! A temp Architect root, a stub `gh` and a fixed clock for the merge-to-check
//! job (#14154). The stub answers from files and logs every argv, so the tests
//! drive the job's own GitHub client and see each request it makes.
#![allow(dead_code)]

use std::path::PathBuf;

use serde_json::{Value, json};
use trusty_architect::FakeClock;
use trusty_architect::il::ledger::Ledger;
use trusty_architect::il::ops::Ctx;
use trusty_architect::il::store::Paths;
use trusty_architect::sched::cli::{Deps, execute};
use trusty_architect::sched::{SchedError, SystemRunner};

#[path = "../exec_stub/mod.rs"]
mod exec_stub;

/// 2023-11-15T00:00:00Z.
pub const T0: i64 = 1_700_006_400;
pub const DAY: i64 = 86_400;
pub const REPO: &str = "example-org/example-repo";

const STUB: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> '@/argv'
for p; do :; done
n=${p##*page=}
case "$p" in
  *labels=status:merged*) f=merged-$n ;;
  *state=all*) f=changed-$n ;;
  */comments*) f=${p%%/comments*}; f=comments-${f##*/} ;;
  */events*) f=${p%%/events*}; f=events-${f##*/} ;;
  *) f=issue-${p##*/} ;;
esac
r=${p#repos/*/}; r=${r%%/*}
if [ -f "@/$r.$f" ]; then exec /bin/cat "@/$r.$f"; fi
if [ -f "@/$f.err" ]; then /bin/cat "@/$f.err" >&2; exit 1; fi
if [ -f "@/$f" ]; then exec /bin/cat "@/$f"; fi
echo 'gh: Not Found (HTTP 404)' >&2
exit 1
"#;

/// One test's world; `mode` is `merge_check.mode`, `""` for no key at all.
pub struct World {
    tmp: tempfile::TempDir,
}

impl World {
    pub fn new(mode: &str) -> Self {
        let w = Self {
            tmp: tempfile::tempdir().unwrap(),
        };
        for d in ["root/local/meta", "root/inbox", "gh"] {
            std::fs::create_dir_all(w.tmp.path().join(d)).unwrap();
        }
        std::fs::write(
            w.root().join("local/architect.json"),
            json!({"repos": {"example-repo": {"slug": REPO}}}).to_string(),
        )
        .unwrap();
        w.mode(mode);
        let clock = FakeClock::new((T0 - 60 * DAY) as f64);
        w.ledger().init(&ctx(&clock), "zz").unwrap();
        let stub = STUB.replace('@', &w.gh().display().to_string());
        exec_stub::write_executable(&w.gh().join("gh"), stub).unwrap();
        w.merged(&[]);
        w.changed(&[]);
        w.reopened(7, &[]);
        w
    }

    pub fn mode(&self, mode: &str) {
        let mut reg = json!({"version": 1, "poll": {"enabled": false}, "jobs": [{
            "id": "job1", "title": "t", "owner": "architect", "kind": "script",
            "script": {"argv": ["x"]}, "schedule": {"every": "1d"}, "enabled": true}]});
        if !mode.is_empty() {
            reg["merge_check"] = json!({"mode": mode});
        }
        std::fs::write(
            self.root().join("local/meta/registry.json"),
            reg.to_string(),
        )
        .unwrap();
    }

    pub fn root(&self) -> PathBuf {
        self.tmp.path().join("root")
    }
    pub fn gh(&self) -> PathBuf {
        self.tmp.path().join("gh")
    }
    pub fn il(&self) -> PathBuf {
        self.root().join("local/il/.trusty-mpm/datg")
    }
    pub fn ledger(&self) -> Ledger {
        Ledger::new(Paths::at(self.il()))
    }

    /// A stub reply: `HTTP 200`, an optional `rel="next"`, then `body`.
    pub fn reply(&self, file: &str, body: &str, next: bool) {
        let link = if next {
            "Link: <https://api.example.com/x?page=2>; rel=\"next\"\r\n"
        } else {
            ""
        };
        let text = format!("HTTP/2.0 200 OK\r\nServer: x\r\n{link}\r\n{body}");
        std::fs::write(self.gh().join(file), text).unwrap();
    }
    /// [`World::reply`] for the repository `example-org/<repo>` alone.
    pub fn only(&self, repo: &str, file: &str, body: &str) {
        self.reply(&format!("{repo}.{file}"), body, false);
    }
    pub fn fail(&self, file: &str, stderr: &str) {
        std::fs::write(self.gh().join(format!("{file}.err")), stderr).unwrap();
    }
    pub fn heal(&self, file: &str) {
        std::fs::remove_file(self.gh().join(format!("{file}.err"))).unwrap();
    }
    pub fn merged(&self, rows: &[Value]) {
        self.reply("merged-1", &json!(rows).to_string(), false);
    }
    pub fn changed(&self, rows: &[Value]) {
        self.reply("changed-1", &json!(rows).to_string(), false);
    }
    pub fn comments(&self, n: u64, rows: &[Value]) {
        self.reply(&format!("comments-{n}"), &json!(rows).to_string(), false);
    }

    /// Issue `n` was reopened at each of `times`; the stub has no other events.
    pub fn reopened(&self, n: u64, times: &[i64]) {
        let mut rows = vec![json!({"event": "closed", "created_at": at(T0)})];
        rows.extend(
            times
                .iter()
                .map(|t| json!({"event": "reopened", "created_at": at(*t)})),
        );
        self.reply(&format!("events-{n}"), &json!(rows).to_string(), false);
    }

    /// Runs the shipped verb at `now`: its output and exit code.
    pub fn try_run(&self, now: i64) -> Result<(String, i32), SchedError> {
        let clock = FakeClock::new(now as f64);
        let argv = ["merge-check", "--root", &self.root().display().to_string()].map(str::to_owned);
        let deps = Deps {
            clock: &clock,
            runner: std::sync::Arc::new(SystemRunner),
            ops: None,
            env: vec![
                (
                    "PATH".into(),
                    format!("{}:/usr/bin:/bin", self.gh().display()),
                ),
                ("HOME".into(), self.tmp.path().display().to_string()),
                ("GH_TOKEN".into(), "never".into()),
            ],
            home: self.tmp.path().to_owned(),
            cwd: PathBuf::from("/nonexistent-cwd"),
            scratch: self.tmp.path().join("scratch"),
            core_activity: None,
        };
        execute(&argv, &deps).map(|o| (o.stdout, o.code))
    }
    /// [`World::try_run`] that must exit with `code`.
    pub fn run(&self, now: i64, code: i32) -> String {
        let (out, got) = self.try_run(now).expect("the verb runs");
        assert_eq!(got, code, "{out}");
        out
    }

    /// Every live verify task, `state.json` and `parked.json` together.
    pub fn tasks(&self) -> Vec<Value> {
        ["state.json", "parked.json"]
            .iter()
            .filter_map(|f| std::fs::read_to_string(self.il().join(f)).ok())
            .flat_map(|t| {
                let v: Value = serde_json::from_str(&t).unwrap();
                v["tasks"].as_array().cloned().unwrap_or_default()
            })
            .filter(|t| {
                t["title"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("verify "))
            })
            .collect()
    }
    /// `alerts.jsonl` rows.
    pub fn alerts(&self) -> Vec<Value> {
        std::fs::read_to_string(self.root().join("inbox/alerts.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }
    /// The full list the last alert points at.
    pub fn list(&self) -> String {
        std::fs::read_to_string(self.root().join("local/meta/merge-check-list.md"))
            .unwrap_or_default()
    }
    /// The argv of every gh call so far.
    pub fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.gh().join("argv"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
    /// Every file under the root with its bytes.
    pub fn files(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let (mut out, mut dirs) = (Vec::new(), vec![self.root()]);
        while let Some(d) = dirs.pop() {
            for e in std::fs::read_dir(&d).unwrap() {
                let p = e.unwrap().path();
                if p.is_dir() {
                    dirs.push(p);
                } else {
                    let bytes = std::fs::read(&p).unwrap();
                    out.push((p, bytes));
                }
            }
        }
        out.sort();
        out
    }
    /// Edits `state.json` in place.
    pub fn edit_state(&self, f: impl FnOnce(&mut Value)) {
        let path = self.il().join("state.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        f(&mut v);
        std::fs::write(&path, v.to_string()).unwrap();
    }
}

pub fn ctx(clock: &FakeClock) -> Ctx<'_> {
    Ctx {
        clock,
        env_session: String::new(),
        warnings: Vec::new(),
    }
}

pub fn at(t: i64) -> String {
    trusty_architect::il::time::fmt_sec(t)
}

pub const BODY: &str = "Text.\n\nAcceptance criteria:\n\n\
    1. The planted issue is caught by the job.\n2. A second run adds nothing.\n\nRefs #1.";

/// An open `status:merged` issue.
pub fn issue(n: u64) -> Value {
    json!({"number": n, "state": "open", "body": BODY, "updated_at": at(T0),
        "closed_at": null, "state_reason": null,
        "labels": [{"name": "status:merged"}, {"name": "ws/pm-alpha"}]})
}
/// Issue `n`, closed as completed at `t`, the label gone.
pub fn closed(n: u64, t: i64) -> Value {
    json!({"number": n, "state": "closed", "body": BODY, "updated_at": at(t),
        "closed_at": at(t), "state_reason": "completed", "labels": []})
}
pub fn comment(t: i64, body: &str) -> Value {
    json!({"created_at": at(t), "author_association": "OWNER", "body": body})
}
