//! The read routes over one assistant's knowledge tree (#14392).
//!
//! Why: the iPad browses, searches and opens what an assistant knows. `ta`
//! owns that tree and the console has no Cargo edge on trusty-assistants
//! (ruling Df0), so each route runs one `ta okg` read verb.
//! What: [`routes`] mounts `POST …/{id}/okg/<verb>` for the six [`Verb`]s;
//! `config_routes::router` puts the gated listener and the owner rule over
//! them. They are `POST` because the query, the type and the
//! entry id are the owner's content, and a request path is logged; no route
//! runs a verb that writes. [`OkgRuns`] bounds the runs: a newer typeahead
//! ends the older one, and the other reads share [`MAX_READS`] permits.
//! No log line holds a query, a title, an id or `ta`'s own text.
//! Test: `tests/assistants_okg.rs`, `okg_log_tests.rs`,
//! `config_access_tests.rs`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};
use tracing::{debug, warn};

use super::InstanceId;
use super::plans::listed_instance;
use super::plans_cli::{EXIT_REFUSED, TA_TIMEOUT, TaFailure, TaOutput, json_object, ta_output};
use crate::server::AppState;

/// The version of `ta okg`'s JSON these routes serve
/// (`trusty-assistants/src/okg_read/mod.rs` `CONTRACT_VERSION`).
const CONTRACT_VERSION: u64 = 1;

/// Exit status of a read that failed (`ta`'s status for any error).
const EXIT_FAILED: i32 = 1;

/// Largest request body read; past it the request is `413`.
const MAX_BODY_BYTES: usize = 8 * 1024;

/// Longest query, in characters.
const MAX_QUERY_CHARS: usize = 256;

/// Longest type or entry id, in characters. An id is a path below the tree.
const MAX_NAME_CHARS: usize = 1024;

/// Longest cursor, in bytes; `ta` prints `<offset>.<16 hex digits>`.
const MAX_CURSOR_BYTES: usize = 64;

/// Most items one page may hold, as `ta okg --limit` allows.
const MAX_PAGE: usize = 200;

/// Largest answer read from `ta`, the limit `ta` itself keeps.
const MAX_REPLY_BYTES: u64 = 1024 * 1024;

/// Reads running at once, typeahead not counted. Each reads the whole tree.
const MAX_READS: usize = 2;

/// The bounds every okg run is under, shared by all requests.
///
/// Why: each keystroke starts a run that reads the whole tree. An older
/// typeahead must not hold up a newer one, nor may runs pile up.
/// What: `reads` holds the permits of the other five verbs. `started` numbers
/// the typeahead requests and `newest` is the highest number that may run, so
/// one typeahead runs at a time, for the whole console.
/// Test: `a_newer_typeahead_ends_the_older_one`,
/// `reads_past_the_cap_are_429_and_typeahead_still_runs`
/// (`tests/assistants_okg.rs`).
pub(crate) struct OkgRuns {
    reads: Semaphore,
    started: AtomicU64,
    newest: watch::Sender<u64>,
    limit: Duration,
}

impl Default for OkgRuns {
    fn default() -> Self {
        Self::with_limit(TA_TIMEOUT)
    }
}

impl OkgRuns {
    fn with_limit(limit: Duration) -> Self {
        Self {
            reads: Semaphore::new(MAX_READS),
            started: AtomicU64::new(0),
            newest: watch::Sender::new(0),
            limit,
        }
    }

    /// Run typeahead number `mine` until it ends or a newer one takes over;
    /// dropping `run` kills its `ta`.
    async fn typeahead<T>(
        &self,
        mine: u64,
        run: impl Future<Output = Result<T, Refusal>>,
    ) -> Result<T, Refusal> {
        let mut newest = self.newest.subscribe();
        self.newest.send_modify(|n| *n = (*n).max(mine));
        let taken_over = async {
            // An error means the sender is gone; `self` holds it.
            let _ = newest.wait_for(|n| *n > mine).await;
        };
        tokio::select! {
            biased;
            () = taken_over => Err(Refusal::new(
                StatusCode::CONFLICT,
                "superseded",
                "a newer typeahead request took over",
            )),
            answer = run => answer,
        }
    }
}

/// One `ta okg` read verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Types,
    List,
    Suggest,
    Search,
    Neighbours,
    Show,
}

impl Verb {
    fn name(self) -> &'static str {
        match self {
            Verb::Types => "types",
            Verb::List => "list",
            Verb::Suggest => "suggest",
            Verb::Search => "search",
            Verb::Neighbours => "neighbours",
            Verb::Show => "show",
        }
    }
}

/// The body of every okg read; [`verb_args`] checks which fields a verb takes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadBody {
    #[serde(rename = "type")]
    kind: Option<String>,
    query: Option<String>,
    id: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

/// Why a read has no answer: the status, the `kind` and the text served.
#[derive(Debug)]
struct Refusal {
    status: StatusCode,
    kind: &'static str,
    message: String,
}

impl Refusal {
    fn new(status: StatusCode, kind: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_input", message)
    }

    fn failed(message: &str) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, "ta_failed", message)
    }
}

/// The six read routes, without a guard of their own: `config_routes::router`
/// merges them under its two layers.
/// Test: `config_access_tests::every_assistants_route_is_classified` and the
/// `CONFIG_READS` cases there.
pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/console/assistants/{id}/okg/types",
            reader(Verb::Types),
        )
        .route("/api/console/assistants/{id}/okg/list", reader(Verb::List))
        .route(
            "/api/console/assistants/{id}/okg/suggest",
            reader(Verb::Suggest),
        )
        .route(
            "/api/console/assistants/{id}/okg/search",
            reader(Verb::Search),
        )
        .route(
            "/api/console/assistants/{id}/okg/neighbours",
            reader(Verb::Neighbours),
        )
        .route("/api/console/assistants/{id}/okg/show", reader(Verb::Show))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
}

fn reader(verb: Verb) -> MethodRouter<AppState> {
    post(
        move |State(state): State<AppState>,
              AxumPath(raw_id): AxumPath<String>,
              body: Result<Bytes, BytesRejection>| async move {
            serve(&state, &raw_id, verb, body).await
        },
    )
}

/// Check the request, run `verb` and serve `ta`'s answer or the refusal.
///
/// What: an unlisted instance is refused by [`listed_instance`] and a bad
/// body by [`verb_args`], both before `ta` runs. The one log line names the
/// verb, the status and the time.
async fn serve(
    state: &AppState,
    raw_id: &str,
    verb: Verb,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    let started = Instant::now();
    // Numbered on arrival, so a slow check never lets an older one win.
    let number = state.assistants_okg.started.fetch_add(1, Ordering::Relaxed) + 1;
    let (id, root) = match listed_instance(state, raw_id).await {
        Ok(found) => found,
        Err(resp) => return resp,
    };
    let answer = answer(state, &id, root, verb, number, body).await;
    let status = answer
        .as_ref()
        .map_or_else(|r| r.status, |_| StatusCode::OK);
    debug!(
        verb = verb.name(),
        status = status.as_u16(),
        ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "assistants: okg read"
    );
    match answer {
        Ok(value) => Json(value).into_response(),
        Err(refusal) => (
            refusal.status,
            Json(json!({
                "error": refusal.message,
                "kind": refusal.kind,
                "instance": id.as_str(),
            })),
        )
            .into_response(),
    }
}

async fn answer(
    state: &AppState,
    id: &InstanceId,
    root: PathBuf,
    verb: Verb,
    number: u64,
    body: Result<Bytes, BytesRejection>,
) -> Result<Value, Refusal> {
    let body = body.map_err(|e| {
        let kind = if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            "too_large"
        } else {
            "invalid_input"
        };
        Refusal::new(e.status(), kind, "the request body could not be read")
    })?;
    // No serde text: it can repeat a part of the body.
    let body: ReadBody = serde_json::from_slice(&body)
        .map_err(|_| Refusal::invalid("the body must be a JSON object of this read's fields"))?;
    let args = verb_args(verb, id, &body).map_err(Refusal::invalid)?;
    let runs = &state.assistants_okg;
    let bin = state.assistants_ta_bin();
    let run = async {
        let output = ta_output(bin.as_deref(), &root, &args, runs.limit, MAX_REPLY_BYTES).await;
        output
            .and_then(|output| read_answer(id, output))
            .unwrap_or_else(|failure| Err(failure_refusal(verb, &failure)))
    };
    if verb == Verb::Suggest {
        return runs.typeahead(number, run).await;
    }
    let _permit = runs.reads.try_acquire().map_err(|_| {
        Refusal::new(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "too many reads are running; try again",
        )
    })?;
    run.await
}

/// The `ta okg` arguments for `verb`: `--json`, the page and the type as
/// flags, then `--` and the text, so no text can read as a flag.
///
/// # Errors
///
/// A message naming no value when a field is missing, not one of this verb's,
/// over its limit, or text `ta` would take for something else.
/// Test: `each_read_runs_its_ta_verb`, `text_that_looks_like_a_flag_stays_text`,
/// `a_bad_request_is_refused_before_ta_runs`.
fn verb_args(verb: Verb, id: &InstanceId, body: &ReadBody) -> Result<Vec<OsString>, String> {
    let ReadBody {
        kind,
        query,
        id: entry,
        ..
    } = body;
    let text = match (verb, kind, query, entry) {
        (Verb::Types, None, None, None) | (Verb::List, _, None, None) => None,
        (Verb::Suggest | Verb::Search, None, Some(query), None) => {
            Some(checked("query", query, MAX_QUERY_CHARS)?)
        }
        (Verb::Neighbours | Verb::Show, None, None, Some(entry)) => {
            Some(checked("id", entry, MAX_NAME_CHARS)?)
        }
        (Verb::Types, ..) => return Err("types takes only `limit` and `cursor`".into()),
        (Verb::List, ..) => return Err("list takes only `type`, `limit` and `cursor`".into()),
        (Verb::Suggest | Verb::Search, ..) => {
            return Err(
                "this read needs `query` and takes only `limit` and `cursor` with it".into(),
            );
        }
        (Verb::Neighbours | Verb::Show, ..) => {
            return Err("this read needs `id` and takes only `limit` and `cursor` with it".into());
        }
    };
    let mut args: Vec<String> = ["okg", verb.name(), id.as_str(), "--json"]
        .map(str::to_owned)
        .to_vec();
    if let Some(limit) = body.limit {
        if !(1..=MAX_PAGE).contains(&limit) {
            return Err(format!("`limit` must be 1 to {MAX_PAGE}"));
        }
        args.push(format!("--limit={limit}"));
    }
    if let Some(cursor) = &body.cursor {
        if cursor.len() > MAX_CURSOR_BYTES || !cursor.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("`cursor` must be a `next_cursor` of this read".into());
        }
        args.push(format!("--cursor={cursor}"));
    }
    if let Some(kind) = kind {
        args.push(format!("--type={}", checked("type", kind, MAX_NAME_CHARS)?));
    }
    if let Some(text) = text {
        args.extend(["--".to_owned(), text.to_owned()]);
    }
    Ok(args.into_iter().map(OsString::from).collect())
}

/// `text` when it may be an argument of `ta`.
fn checked<'a>(field: &str, text: &'a str, max_chars: usize) -> Result<&'a str, String> {
    if text.trim().is_empty() {
        return Err(format!("`{field}` is empty"));
    }
    if text.chars().count() > max_chars {
        return Err(format!("`{field}` is over {max_chars} characters"));
    }
    // An argument ends at a NUL, so no process can be given one.
    if text.contains('\0') {
        return Err(format!("`{field}` holds a NUL character"));
    }
    // `ta` prints its version for either word anywhere, also after `--`
    // (`trusty-assistants/src/cli.rs` `classify`).
    if matches!(text, "-V" | "--version") {
        return Err(format!("`{field}` cannot be the word -V or --version"));
    }
    Ok(text)
}

/// `ta`'s answer, or the refusal it printed; `Err` when it is neither.
///
/// What: an answer of another version or of another instance is never served.
/// An exit [`EXIT_REFUSED`] without a JSON refusal is a `ta` from before these
/// verbs, whose command line does not know them.
fn read_answer(id: &InstanceId, output: TaOutput) -> Result<Result<Value, Refusal>, TaFailure> {
    match output.code {
        Some(0) => {
            let value = json_object(&output.stdout)?;
            if value["version"] != CONTRACT_VERSION || value["instance"] != id.as_str() {
                let text = "another version or instance".to_owned();
                return Err(TaFailure::BadOutput(text));
            }
            Ok(Ok(value))
        }
        Some(code @ (EXIT_REFUSED | EXIT_FAILED)) => match json_object(&output.stdout) {
            Ok(value) => Ok(Err(kind_refusal(&value["error"]))),
            Err(_) if code == EXIT_REFUSED => Ok(Err(Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ta_outdated",
                "the installed ta cannot read a knowledge tree this way; update it",
            ))),
            Err(failure) => Err(failure),
        },
        code => Err(TaFailure::Failed {
            code,
            stderr: String::new(),
        }),
    }
}

/// The status and the fixed text of a JSON refusal's kind.
///
/// Why: `ta`'s own message can repeat an entry id, so it is not passed on.
/// `unreadable` is `500`, not `503`: the tree or the entry cannot be read, a
/// retry does not help, and `503` says that `ta` is missing or too old.
/// Test: `each_refusal_kind_has_its_status`.
fn kind_refusal(error: &Value) -> Refusal {
    let (status, kind, message) = match error["kind"].as_str() {
        Some("not_found") => (
            StatusCode::NOT_FOUND,
            "not_found",
            "this assistant has no such entry",
        ),
        Some("ambiguous") => (
            StatusCode::CONFLICT,
            "ambiguous",
            "several entries have this name; send an id",
        ),
        Some("changed") => (
            StatusCode::CONFLICT,
            "changed",
            "the cursor does not fit any more; start at the first page",
        ),
        Some("invalid_input") => (
            StatusCode::BAD_REQUEST,
            "invalid_input",
            "ta refused a field of this read",
        ),
        Some("unreadable") => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "unreadable",
            "the knowledge tree or this entry cannot be read",
        ),
        _ => return Refusal::failed("ta refused the read for an unknown reason"),
    };
    Refusal::new(status, kind, message)
}

/// Map a [`TaFailure`] to its refusal; a log line only for a failed run.
///
/// Why: the log gets the kind of failure and the exit code, never `ta`'s
/// text or a parse error, which can repeat what the tree holds.
/// Test: `okg_log_tests::no_content_reaches_the_log`.
fn failure_refusal(verb: Verb, failure: &TaFailure) -> Refusal {
    let (reason, code) = match failure {
        TaFailure::Missing => {
            return Refusal::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "ta_missing",
                "the ta binary was not found beside the console or on PATH",
            );
        }
        TaFailure::Timeout => {
            return Refusal::new(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                "ta did not finish in time",
            );
        }
        TaFailure::Spawn(_) => ("not started", None),
        TaFailure::Failed { code, .. } => ("failed", *code),
        TaFailure::BadOutput(_) | TaFailure::Refused(_) => ("bad output", None),
    };
    warn!(
        verb = verb.name(),
        reason, code, "assistants: ta okg failed"
    );
    Refusal::failed("ta gave no usable answer; see the console log")
}

impl AppState {
    /// End an okg run after `limit` instead of [`TA_TIMEOUT`].
    /// Test: `a_slow_read_is_504` (`tests/assistants_okg.rs`).
    #[must_use]
    pub fn with_assistants_okg_limit(mut self, limit: Duration) -> Self {
        self.assistants_okg = Arc::new(OkgRuns::with_limit(limit));
        self
    }
}
