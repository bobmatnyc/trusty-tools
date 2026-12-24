//! `dashboard_lifecycle.py`: the dashboard's `POST /api/projects/<verb>` routes (#12287).
//!
//! Why: the Projects view's Archive, Decommission and Restore buttons call
//! the same implementation as the CLI.
//! What: [`Lifecycle`] keeps one job per `action:project`; `plan` is a dry
//! run with the confirm token, `run` starts a live run on a thread (one at a
//! time; it needs the token a plan returned, and decommission also the typed
//! name), `status` reports `none`, `running`, `done` or `failed` with the
//! steps seen so far. [`handle`] routes one request: architect mode only,
//! the request guard first, then the verb. The guard itself
//! (`dashboard_secrets.refusal`: Origin, Host, Content-Type, CSRF) belongs to
//! the dashboard server (W5b) and is passed in. A run that panics is a
//! failed job (the script's `except Exception`), never a job left running.
//! The console dashboard serves these routes behind the ported guard
//! (#12717 PR3b). "One run at a time" holds per [`Lifecycle`]: the Python
//! server and the console each keep their own jobs, so two-server lifecycle
//! runs are UNSUPPORTED until PR3d (no lockfile is taken).
//! Test: `lifecycle_dashboard_matches_the_goldens`, `a_panicking_run_is_a_failed_job`,
//! `a_panicking_factory_leaves_no_running_job`, `a_non_text_confirm_is_no_typed_name`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Map, Value, json};

use super::{Ctx, LifecycleError, VERBS, execute};

/// The dashboard's verbs under `/api/projects`.
pub const ROUTE_VERBS: [&str; 4] = ["session", "plan", "run", "status"];

/// `dashboard_secrets.Refused`: an HTTP status, an error code, a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The HTTP status.
    pub status: u16,
    /// The error code.
    pub code: String,
    /// The message.
    pub message: String,
}

fn refused(status: u16, code: &str, message: &str) -> Refused {
    Refused {
        status,
        code: code.into(),
        message: message.into(),
    }
}

/// Why a route did not answer 200.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    /// A 4xx the route chose.
    Refused(Refused),
    /// An exception: a 500 that names only the type.
    Internal(LifecycleError),
}

impl From<Refused> for RouteError {
    fn from(r: Refused) -> Self {
        Self::Refused(r)
    }
}

/// Builds a fresh context for each plan or run.
pub type CtxFactory = Arc<dyn Fn() -> Ctx + Send + Sync>;

#[derive(Debug, Clone)]
struct Job {
    state: String,
    steps: Map<String, Value>,
    plan: Option<Value>,
}

type Jobs = Arc<Mutex<BTreeMap<String, Job>>>;

fn lock(jobs: &Jobs) -> MutexGuard<'_, BTreeMap<String, Job>> {
    // A poisoned lock still holds consistent job rows (each write is one insert).
    jobs.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `Lifecycle`: the jobs and the context factory.
pub struct Lifecycle {
    factory: CtxFactory,
    on_done: Arc<dyn Fn() + Send + Sync>,
    jobs: Jobs,
}

/// `_check(b)`: `(action, project.strip())`.
fn check(b: &Map<String, Value>) -> Result<(String, String), Refused> {
    let bad = || {
        refused(
            400,
            "bad_request",
            "action is archive, decommission or restore; project is owner/project",
        )
    };
    let action = b
        .get("action")
        .and_then(Value::as_str)
        .filter(|a| VERBS.contains(a))
        .ok_or_else(bad)?;
    let project = b.get("project").and_then(Value::as_str).ok_or_else(bad)?;
    let stripped = crate::pystr::strip(project);
    if stripped.is_empty() || project.chars().count() > 200 {
        return Err(bad());
    }
    Ok((action.to_owned(), stripped.to_owned()))
}

fn pick(plan: &Value, keys: &[&str]) -> Map<String, Value> {
    keys.iter()
        .map(|k| {
            (
                (*k).to_owned(),
                plan.get(*k).cloned().unwrap_or(Value::Null),
            )
        })
        .collect()
}

impl Lifecycle {
    /// A lifecycle whose runs call `on_done` when they finish.
    pub fn new(factory: CtxFactory, on_done: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            factory,
            on_done,
            jobs: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// `plan(b)`: the dry run, with `needs_name` for a decommission.
    ///
    /// # Errors
    /// [`RouteError::Refused`] for a bad request, [`RouteError::Internal`] for an exception.
    pub fn plan(&self, b: &Map<String, Value>) -> Result<Value, RouteError> {
        let (action, project) = check(b)?;
        let mut ctx = (self.factory)();
        let p = execute(&mut ctx, &action, &project, false, None, None)
            .map_err(RouteError::Internal)?;
        let mut out = pick(
            &p.to_value(),
            &[
                "verb", "label", "alias", "root", "target", "refusals", "steps", "token",
            ],
        );
        out.insert("needs_name".into(), json!(action == "decommission"));
        Ok(Value::Object(out))
    }

    /// `run(b)`: starts the live run on a thread; `{"state": "running"}`.
    ///
    /// # Errors
    /// 400 without a token, 409 while another run is running.
    pub fn run(&self, b: &Map<String, Value>) -> Result<Value, RouteError> {
        let (action, project) = check(b)?;
        let token = b
            .get("token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| refused(400, "bad_request", "run needs the token a plan returned"))?
            .to_owned();
        let key = format!("{action}:{}", project.to_lowercase());
        {
            let mut jobs = lock(&self.jobs);
            if jobs.values().any(|j| j.state == "running") {
                return Err(refused(
                    409,
                    "busy",
                    "another archive/decommission/restore is running",
                )
                .into());
            }
            jobs.insert(
                key.clone(),
                Job {
                    state: "running".into(),
                    steps: Map::new(),
                    plan: None,
                },
            );
        }
        // #12287: a panic before the thread owns the job marks it failed,
        // or every later run would answer 409.
        let mut guard = FailOnUnwind {
            jobs: Arc::clone(&self.jobs),
            key: key.clone(),
            armed: true,
        };
        let mut ctx = (self.factory)();
        let (jobs, k) = (Arc::clone(&self.jobs), key.clone());
        ctx.on_step = Box::new(move |s| {
            if let Some(j) = lock(&jobs).get_mut(&k) {
                j.steps.insert(
                    s.step.clone(),
                    json!({"status": s.status, "detail": s.detail}),
                );
            }
        });
        // #12287: a non-string `confirm` is no typed name (the script raised on it).
        let confirm = b.get("confirm").and_then(Value::as_str).map(str::to_owned);
        let (jobs, on_done) = (Arc::clone(&self.jobs), Arc::clone(&self.on_done));
        std::thread::spawn(move || {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                execute(
                    &mut ctx,
                    &action,
                    &project,
                    true,
                    Some(&token),
                    confirm.as_deref(),
                )
            }));
            let (plan, state) = match res {
                Ok(Ok(p)) => {
                    let ok = p.ok == Some(true);
                    let v = p.to_value();
                    let mut m = pick(&v, &["verb", "label", "refusals", "steps"]);
                    m.insert("ok".into(), json!(ok));
                    (Value::Object(m), if ok { "done" } else { "failed" })
                }
                Ok(Err(e)) => (internal(&e.kind), "failed"),
                Err(_) => (internal("panic"), "failed"),
            };
            if let Some(j) = lock(&jobs).get_mut(&key) {
                (j.plan, j.state) = (Some(plan), state.to_owned());
            }
            on_done();
        });
        guard.armed = false;
        Ok(json!({"state": "running"}))
    }

    /// `status(b)`: the job for `action:project`, or `{"state": "none"}`.
    ///
    /// # Errors
    /// 400 for a bad request.
    pub fn status(&self, b: &Map<String, Value>) -> Result<Value, RouteError> {
        let (action, project) = check(b)?;
        let jobs = lock(&self.jobs);
        Ok(
            match jobs.get(&format!("{action}:{}", project.to_lowercase())) {
                None => json!({"state": "none"}),
                Some(j) => json!({"state": j.state, "steps": j.steps, "plan": j.plan}),
            },
        )
    }
}

/// Why: `run` marks a job `running` before it builds the context and starts
/// the thread; a panic there must not leave it running.
/// What: while armed, dropping it (an unwind) marks the job `failed` with the
/// `internal`/`panic` refusal; the panic itself still propagates.
/// Test: `a_panicking_factory_leaves_no_running_job`.
struct FailOnUnwind {
    jobs: Jobs,
    key: String,
    armed: bool,
}

impl Drop for FailOnUnwind {
    fn drop(&mut self) {
        if self.armed
            && let Some(j) = lock(&self.jobs).get_mut(&self.key)
        {
            (j.plan, j.state) = (Some(internal("panic")), "failed".to_owned());
        }
    }
}

fn internal(kind: &str) -> Value {
    json!({"refusals": [{"code": "internal", "detail": kind}], "steps": [], "ok": false})
}

/// One reply: the status, the JSON body, and a line for the server's stderr.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// The HTTP status.
    pub status: u16,
    /// The JSON body.
    pub body: Value,
    /// What the server writes to stderr, if anything.
    pub log: Option<String>,
}

fn err(status: u16, code: &str, message: &str) -> Reply {
    Reply {
        status,
        body: json!({"error": message, "code": code}),
        log: None,
    }
}

/// `dashboard_secrets._body`: the request body as a JSON object.
///
/// # Errors
/// 400 when it is not JSON or not an object.
pub fn body_object(raw: &[u8]) -> Result<Map<String, Value>, Refused> {
    let raw: &[u8] = if raw.is_empty() { b"{}" } else { raw };
    let invalid = || refused(400, "bad_request", "request body is not valid JSON");
    let text = std::str::from_utf8(raw).map_err(|_| invalid())?;
    crate::pyjson_load::loads(text).map_err(|_| invalid())?;
    match serde_json::from_str::<Value>(text).map_err(|_| invalid())? {
        Value::Object(m) => Ok(m),
        _ => Err(refused(
            400,
            "bad_request",
            "request body must be a JSON object",
        )),
    }
}

/// `handle(handler, parts, ...)`: one `POST /api/projects/<parts>` request.
///
/// `guard(kind)` is `dashboard_secrets.refusal` for the request, called with
/// `"session"`, `"list"` (a lifecycle verb) or `""` (no such verb).
/// What: [`admit`], then [`answer`] over `raw_body`.
pub fn handle(
    mode: &str,
    parts: &[&str],
    guard: impl FnOnce(&str) -> Option<(u16, String, String)>,
    raw_body: &[u8],
    csrf: &str,
    lifecycle: &Lifecycle,
) -> Reply {
    match admit(mode, parts, guard) {
        Ok(verb) => answer(verb, raw_body, csrf, lifecycle),
        Err(reply) => reply,
    }
}

/// Why: the server must not read a request body the guard refuses (#14001).
/// What: the mode check and the guard of [`handle`], in its order: `Ok(verb)`
/// when the request may go on (`verb` is `""` for a path with no single
/// verb), else the refusal [`Reply`].
/// Test: `a_refused_lifecycle_write_reads_no_body` (`live_views/tests.rs`).
// #14001: split from `handle` so the caller reads the body after the guard.
pub fn admit<'a>(
    mode: &str,
    parts: &[&'a str],
    guard: impl FnOnce(&str) -> Option<(u16, String, String)>,
) -> Result<&'a str, Reply> {
    let verb = if parts.len() == 1 { parts[0] } else { "" };
    if mode != "architect" {
        return Err(err(404, "not_found", "no such path"));
    }
    let kind = if verb == "session" {
        "session"
    } else if ROUTE_VERBS.contains(&verb) {
        "list"
    } else {
        ""
    };
    if let Some((status, code, message)) = guard(kind) {
        return Err(err(status, &code, &message));
    }
    Ok(verb)
}

/// `verb`'s answer once [`admit`] let the request on: the session token, or
/// the lifecycle verb over the body.
pub fn answer(verb: &str, raw_body: &[u8], csrf: &str, lifecycle: &Lifecycle) -> Reply {
    if verb == "session" {
        return Reply {
            status: 200,
            body: json!({"csrf": csrf}),
            log: None,
        };
    }
    let res = body_object(raw_body)
        .map_err(RouteError::from)
        .and_then(|b| match verb {
            "plan" => lifecycle.plan(&b),
            "run" => lifecycle.run(&b),
            "status" => lifecycle.status(&b),
            other => Err(RouteError::Internal(LifecycleError::new(
                "AttributeError",
                format!(
                    "'Lifecycle' object has no attribute {}",
                    crate::pystr::py_repr(other)
                ),
            ))),
        });
    match res {
        Ok(body) => Reply {
            status: 200,
            body,
            log: None,
        },
        Err(RouteError::Refused(r)) => err(r.status, &r.code, &r.message),
        Err(RouteError::Internal(e)) => Reply {
            log: Some(format!(
                "dashboard-serve: projects route {verb} failed ({})\n",
                e.kind
            )),
            ..err(500, "internal", "internal error")
        },
    }
}
