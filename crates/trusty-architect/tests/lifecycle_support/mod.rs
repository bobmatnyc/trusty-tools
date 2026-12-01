//! #12287: the synthetic world and the fake ports the lifecycle tests share.
//!
//! The same world `fixtures/lifecycle/gen.py` builds: a temp dir W holding a
//! bare remote, a checkout at `work/o/proj` with one pushed commit (fixed
//! author and dates, so every SHA repeats the golden's), and a palace
//! `palaces/o-proj`. [`Fake`] is gen.py's `FakePorts`: git is real, gh,
//! tmux, tm, search and memory answer from [`FakeState`].

#![allow(dead_code)]

use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex};

use serde_json::Value;
use trusty_architect::lifecycle::{Ctx, Index, LifecycleError, Ports, Ran, Row, SystemPorts, run};

/// gen.py's `GIT_ENV`.
pub const GIT_ENV: [(&str, &str); 8] = [
    ("GIT_AUTHOR_NAME", "t"),
    ("GIT_AUTHOR_EMAIL", "t@example.invalid"),
    ("GIT_COMMITTER_NAME", "t"),
    ("GIT_COMMITTER_EMAIL", "t@example.invalid"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_SYSTEM", "/dev/null"),
    ("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z"),
    ("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z"),
];

/// The process environment with [`GIT_ENV`] over it.
pub fn git_env() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| !GIT_ENV.iter().any(|(g, _)| g == k))
        .collect();
    env.extend(
        GIT_ENV
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    env
}

/// `git -C cwd args` with [`GIT_ENV`]; panics on failure.
pub fn git(cwd: &str, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .envs(GIT_ENV)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// Writes `name` in `root`, then adds and commits it.
pub fn commit(root: &str, name: &str, text: &str) {
    std::fs::write(Path::new(root).join(name), text).unwrap();
    git(root, &["add", name]);
    git(root, &["commit", "-q", "-m", &format!("c {name}")]);
}

/// A built world: the temp dir (kept alive), W and the checkout.
pub struct World {
    pub tmp: tempfile::TempDir,
    pub w: String,
    pub root: String,
}

/// gen.py's `world()`.
pub fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let w = std::fs::canonicalize(tmp.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let remote = format!("{w}/remote.git");
    let root = format!("{w}/work/o/proj");
    let st = Command::new("git")
        .args(["init", "-q", "--bare", "-b", "main", &remote])
        .envs(GIT_ENV)
        .status()
        .unwrap();
    assert!(st.success());
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-q", "-b", "main"]);
    git(&root, &["remote", "add", "origin", &remote]);
    commit(&root, "a.txt", "one");
    git(&root, &["push", "-q", "-u", "origin", "main"]);
    let pal = format!("{w}/palaces/o-proj");
    std::fs::create_dir_all(&pal).unwrap();
    std::fs::write(format!("{pal}/kg.redb"), "graph").unwrap();
    std::fs::write(format!("{pal}/recall.redb"), "recall").unwrap();
    std::fs::write(
        format!("{pal}/palace.json"),
        format!(r#"{{"id": "o-proj", "data_dir": "{pal}"}}"#),
    )
    .unwrap();
    World { tmp, w, root }
}

/// What the fake answers, and what it saw.
#[derive(Default)]
pub struct FakeState {
    pub root: String,
    pub tmux: Vec<String>,
    pub tmux_error: Option<String>,
    pub sessions: Vec<Value>,
    pub sessions_error: Option<String>,
    pub swallow_push: bool,
    pub owner: Option<String>,
    pub indexes: Vec<Index>,
    pub search_error: Option<String>,
    pub remove_fails: bool,
    pub removed: Vec<String>,
    pub calls: Vec<Vec<String>>,
    pub gate: Option<Arc<(Mutex<bool>, Condvar)>>,
}

/// gen.py's `FakePorts`.
pub struct Fake {
    pub st: Arc<Mutex<FakeState>>,
    pub inner: SystemPorts,
    pub env: Vec<(String, String)>,
}

impl Fake {
    /// A fake over the world `w` with gen.py's defaults.
    pub fn new(w: &World) -> (Self, Arc<Mutex<FakeState>>) {
        let st = Arc::new(Mutex::new(FakeState {
            root: w.root.clone(),
            owner: Some("o".into()),
            indexes: vec![
                Index {
                    id: "proj".into(),
                    roots: vec![w.root.clone()],
                },
                Index {
                    id: "other".into(),
                    roots: vec![format!("{}/elsewhere", w.w)],
                },
            ],
            ..FakeState::default()
        }));
        (Self::sharing(w, &st), st)
    }

    /// Another fake on the same state.
    pub fn sharing(w: &World, st: &Arc<Mutex<FakeState>>) -> Self {
        let mut inner = SystemPorts::new(vec![("HOME".into(), w.w.clone())], Default::default());
        inner.palaces_dir = format!("{}/palaces", w.w);
        inner.mpm_root = format!("{}/mpm", w.w);
        Self {
            st: Arc::clone(st),
            inner,
            env: git_env(),
        }
    }

    fn s(&self) -> std::sync::MutexGuard<'_, FakeState> {
        self.st.lock().unwrap()
    }
}

impl Ports for Fake {
    fn registered(&self) -> Result<Vec<Row>, LifecycleError> {
        let s = self.s();
        Ok(vec![Row {
            name: "proj".into(),
            path: Some(s.root.clone()),
            owner: s.owner.clone(),
            repo: s.owner.as_ref().map(|_| "proj".into()),
        }])
    }
    fn record_config_dir(&self, _alias: &str) -> Result<Option<String>, LifecycleError> {
        Ok(None)
    }
    fn tmux_paths(&self) -> Result<Vec<String>, String> {
        let gate = self.s().gate.clone();
        if let Some(g) = gate {
            let (m, cv) = &*g;
            let open = m.lock().unwrap();
            let _ = cv
                .wait_timeout_while(open, std::time::Duration::from_secs(10), |o| !*o)
                .unwrap();
        }
        let s = self.s();
        match &s.tmux_error {
            Some(e) => Err(e.clone()),
            None => Ok(s.tmux.clone()),
        }
    }
    fn tm_sessions(&self) -> Result<Vec<Value>, String> {
        let s = self.s();
        match &s.sessions_error {
            Some(e) => Err(e.clone()),
            None => Ok(s.sessions.clone()),
        }
    }
    fn git(&self, root: &str, args: &[&str]) -> Result<Ran, LifecycleError> {
        let cmd: Vec<&str> = ["git", "-C", root]
            .into_iter()
            .chain(args.iter().copied())
            .collect();
        run(&cmd, Some(&self.env), 60)
    }
    fn git_net(
        &self,
        root: &str,
        args: &[&str],
        _cfg: Option<&str>,
    ) -> Result<Ran, LifecycleError> {
        let swallow = {
            let mut s = self.s();
            s.calls.push(args.iter().map(|a| (*a).to_owned()).collect());
            s.swallow_push && args.first() == Some(&"push")
        };
        if swallow {
            return Ok(Ran {
                code: 0,
                out: String::new(),
                err: String::new(),
            });
        }
        self.git(root, args)
    }
    fn gh_config_dir(&self, _owner: Option<&str>, _record_dir: Option<&str>) -> Option<String> {
        Some("/fake/gh".into())
    }
    fn remote_ok(&self, url: &str, _label: &str) -> Option<String> {
        url.is_empty().then(|| "no origin".into())
    }
    fn gh_reach(&self, _label: &str, _cfg: &str) -> Result<(bool, String), LifecycleError> {
        Ok((true, String::new()))
    }
    fn search_indexes(&self) -> Result<Vec<Index>, String> {
        let s = self.s();
        match &s.search_error {
            Some(e) => Err(e.clone()),
            None => Ok(s.indexes.clone()),
        }
    }
    fn search_remove(&self, index_id: &str) -> Result<(bool, String), LifecycleError> {
        let mut s = self.s();
        if s.remove_fails {
            return Ok((false, "index busy".into()));
        }
        s.removed.push(index_id.to_owned());
        s.indexes.retain(|i| i.id != index_id);
        Ok((true, String::new()))
    }
    fn pinned_palace(&self, root: &str) -> Result<Option<String>, String> {
        self.inner.pinned_palace(root)
    }
    fn palace_dirs(&self) -> Result<Vec<String>, String> {
        self.inner.palace_dirs()
    }
    fn palace_data_dir(&self, name: &str) -> Option<String> {
        self.inner.palace_data_dir(name)
    }
    fn palace_vectors(&self, _name: &str) -> Option<i64> {
        Some(7)
    }
    fn memory_version(&self) -> Option<String> {
        Some("trusty-memory 0.0-test".into())
    }
    fn palace_compact_measure(&self, _name: &str) -> (bool, String) {
        (true, "dry-run ok".into())
    }
    fn now(&self) -> f64 {
        1_800_000_000.0
    }
}

/// gen.py's `Ctx`: archives, memory copies, state and ledger under W.
pub fn ctx(w: &World, ports: Fake) -> Ctx {
    Ctx::new(
        Box::new(ports),
        &format!("{}/archives", w.w),
        &format!("{}/mem", w.w),
        &format!("{}/state.json", w.w),
        &format!("{}/ledger.jsonl", w.w),
    )
}
