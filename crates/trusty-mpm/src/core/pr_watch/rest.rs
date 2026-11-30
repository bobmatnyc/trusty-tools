//! The PR watch's REST reads, conditional on `ETag` (#11233).
//!
//! Why: the daemon polled every watched PR with `gh pr view`, a GraphQL
//! query that spends the shared 5000-point hourly GraphQL quota on every
//! tick. With several watched PRs that drained the quota within minutes of
//! its reset. REST reads draw on a separate budget, and a conditional REST
//! request answered `304 Not Modified` costs none of it.
//! What: [`rest_view`] builds the same [`PrSnapshot`] `gh pr view` gave from
//! three REST reads — the pull, the head's check runs, the head's combined
//! commit status — through a caller-supplied getter. [`conditional_get`] is
//! that getter's body: it sends `If-None-Match` with the cached `ETag`, reads
//! the `gh api --include` reply with [`parse_included`], answers a 304 from
//! the cache, and turns every other non-2xx reply into an error. Nothing here
//! reads a 304, an error or an unparsable body as an empty or closed PR.
//! Test: `rest_tests.rs`; `daemon/services/pr_watch_identity_tests.rs`.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::Context as _;
use serde::Deserialize;
use serde_json::{Value, json};

use super::gh::PrSnapshot;
use crate::core::pr_rollup::RollupEntry;

/// The most cached replies the reader keeps.
///
/// Why: check-run paths are keyed by head SHA, so every pushed head adds
/// entries. Clearing the cache at the bound costs one unconditional read per
/// path, never a wrong answer.
pub const ETAG_CACHE_MAX: usize = 512;

/// Entries asked for per page of check runs or statuses (GitHub's maximum).
pub const PAGE_SIZE: usize = 100;

/// The most pages read per list before the read is refused as truncated.
///
/// Why: judging a partial rollup could miss a failed check; past this bound
/// the read fails closed instead.
pub const PAGES_MAX: u32 = 10;

/// The stdout `gh api --include` printed, with its exit status.
#[derive(Debug, Clone)]
pub struct RawOut {
    /// Whether `gh` exited zero. A 304 exits non-zero (`gh: HTTP 304`).
    pub success: bool,
    /// The exit status, for messages.
    pub status: String,
    /// The status line, headers, a blank line, then the body.
    pub stdout: String,
    /// `gh`'s own error line, e.g. `gh: API rate limit exceeded … (HTTP 403)`.
    pub stderr: String,
}

/// One parsed `gh api --include` reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The HTTP status code.
    pub status: u16,
    /// The `ETag` header, quotes kept, as `If-None-Match` wants it back.
    pub etag: Option<String>,
    /// Everything after the blank line that ends the headers.
    pub body: String,
}

/// Parse `gh api --include` stdout: `HTTP/2.0 200 OK`, headers, a blank line, the body.
///
/// # Errors
/// The first line is not an HTTP status line.
///
/// Test: `parse_included_reads_status_etag_and_body`.
pub fn parse_included(stdout: &str) -> anyhow::Result<Reply> {
    let mut headers = Vec::new();
    let mut body_at = stdout.len();
    let mut offset = 0;
    for line in stdout.split_inclusive('\n') {
        offset += line.len();
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            body_at = offset;
            break;
        }
        headers.push(line);
    }
    let status_line = headers.first().copied().unwrap_or_default();
    let mut parts = status_line.split_whitespace();
    let status = match (parts.next(), parts.next()) {
        (Some(proto), Some(code)) if proto.starts_with("HTTP/") => code.parse::<u16>().ok(),
        _ => None,
    }
    .with_context(|| format!("no HTTP status line in the reply: {status_line:?}"))?;
    let etag = headers.iter().skip(1).find_map(|h| {
        let (name, value) = h.split_once(':')?;
        name.trim()
            .eq_ignore_ascii_case("etag")
            .then(|| value.trim().to_string())
            .filter(|v| !v.is_empty())
    });
    Ok(Reply {
        status,
        etag,
        body: stdout.get(body_at..).unwrap_or_default().to_string(),
    })
}

/// A read's body, and whether it came over the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fetched {
    /// A 2xx reply: the body is new.
    Fresh(String),
    /// A 304 reply: the body is the cached one, unchanged since it was read.
    NotModified(String),
}

impl Fetched {
    /// The body, whichever way it came.
    pub fn body(&self) -> &str {
        match self {
            Self::Fresh(b) | Self::NotModified(b) => b,
        }
    }

    /// Whether the body is new.
    pub fn is_fresh(&self) -> bool {
        matches!(self, Self::Fresh(_))
    }
}

/// The last `(ETag, body)` per request path.
#[derive(Debug, Default)]
pub struct EtagCache {
    inner: Mutex<HashMap<String, (String, String)>>,
}

impl EtagCache {
    /// The cached `(ETag, body)` for `path`.
    pub fn get(&self, path: &str) -> Option<(String, String)> {
        let map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        map.get(path).cloned()
    }

    /// Cache `body` under `etag` for `path`; the whole cache clears at
    /// [`ETAG_CACHE_MAX`].
    pub fn put(&self, path: &str, etag: String, body: String) {
        let mut map = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        if map.len() >= ETAG_CACHE_MAX && !map.contains_key(path) {
            map.clear();
        }
        map.insert(path.to_string(), (etag, body));
    }
}

/// One conditional REST read of `path` through `run`.
///
/// Why: AC1 of #11233 — an unchanged PR must cost no quota, and a 304 must
/// never read as an error, an empty PR or a closed one.
/// What: builds `api --include [-H If-None-Match: <etag>] <path>`, runs it,
/// and settles the reply: a 304 answers the cached body as
/// [`Fetched::NotModified`] (a 304 with nothing cached is an error); a 2xx
/// with a zero exit is [`Fetched::Fresh`], its `ETag` cached; anything else —
/// a 4xx/5xx, a rate-limit refusal, no status line — is an error carrying
/// `gh`'s stderr and the HTTP status, so `classify_any` still sees a limit,
/// and the cache is left as it was.
/// Test: `a_second_read_sends_the_etag_and_a_304_answers_the_cached_body`,
/// `a_304_with_nothing_cached_is_an_error`,
/// `a_rate_limited_reply_is_an_error_the_loop_classifies`.
pub fn conditional_get(
    cache: &EtagCache,
    path: &str,
    run: impl FnOnce(&[&str]) -> anyhow::Result<RawOut>,
) -> anyhow::Result<Fetched> {
    let cached = cache.get(path);
    let header = cached
        .as_ref()
        .map(|(etag, _)| format!("If-None-Match: {etag}"));
    let mut args = vec!["api", "--include"];
    if let Some(h) = &header {
        args.extend(["-H", h.as_str()]);
    }
    args.push(path);
    let out = run(&args)?;
    let label = format!("gh api {path}");
    let reply = parse_included(&out.stdout).map_err(|e| {
        anyhow::anyhow!(
            "`{label}` failed ({}): {}: {e:#}",
            out.status,
            out.stderr.trim()
        )
    })?;
    match reply.status {
        // #11233: a 304 is "no change"; it is answered from the cache, never empty.
        304 => cached
            .map(|(_, body)| Fetched::NotModified(body))
            .with_context(|| format!("`{label}` answered 304 with no cached body")),
        200..=299 if out.success => {
            if let Some(etag) = reply.etag {
                cache.put(path, etag, reply.body.clone());
            }
            Ok(Fetched::Fresh(reply.body))
        }
        code => {
            let body: String = reply.body.trim().chars().take(300).collect();
            anyhow::bail!(
                "`{label}` failed ({}, HTTP {code}): {} {body}",
                out.status,
                out.stderr.trim()
            )
        }
    }
}

/// The REST pull's fields a snapshot needs.
#[derive(Debug, Deserialize)]
struct RestPull {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    merged: Option<bool>,
    #[serde(default)]
    merged_at: Option<String>,
    #[serde(default)]
    head: Option<RestRef>,
    #[serde(default)]
    base: Option<RestRef>,
}

#[derive(Debug, Deserialize)]
struct RestRef {
    #[serde(default)]
    sha: Option<String>,
    #[serde(default, rename = "ref")]
    name: Option<String>,
}

/// A REST pull as `(state, head, base)`, state spelled as `gh pr view` spells it.
///
/// What: `merged` or a `merged_at` is `MERGED`; `closed` is `CLOSED`; `open`
/// is `OPEN`. Any other state, or a missing head SHA or base ref, is an
/// error, so a body that is not a pull never reads as closed.
///
/// # Errors
/// Not JSON, an unknown or missing `state`, no `head.sha` or `base.ref`.
///
/// Test: `parse_rest_pull_maps_state_head_and_base`,
/// `an_unparsable_pull_is_an_error_never_closed`.
pub fn parse_rest_pull(body: &str) -> anyhow::Result<(String, String, String)> {
    let pull: RestPull = serde_json::from_str(body).context("cannot parse the REST pull JSON")?;
    let nonempty = |v: Option<String>, name: &str| {
        v.map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .with_context(|| format!("the REST pull has no `{name}`"))
    };
    let merged = pull.merged == Some(true) || pull.merged_at.is_some_and(|m| !m.is_empty());
    let raw = nonempty(pull.state, "state")?;
    let state = match raw.to_ascii_lowercase().as_str() {
        _ if merged => "MERGED",
        "closed" => "CLOSED",
        "open" => "OPEN",
        _ => anyhow::bail!("the REST pull has an unknown state {raw:?}"),
    };
    let head = nonempty(pull.head.and_then(|r| r.sha), "head.sha")?;
    let base = nonempty(pull.base.and_then(|r| r.name), "base.ref")?;
    Ok((state.to_string(), head, base))
}

/// The upper-cased string at `v[key]`, or JSON null.
fn upper(v: &Value, key: &str) -> Value {
    v.get(key)
        .and_then(Value::as_str)
        .map_or(Value::Null, |s| Value::String(s.to_ascii_uppercase()))
}

/// The JSON array at `body[key]` and the reply's `total_count`.
fn list<'a>(body: &'a Value, key: &str) -> anyhow::Result<(&'a [Value], u64)> {
    let items = body
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .with_context(|| format!("the REST reply has no `{key}` array"))?;
    let total = body
        .get("total_count")
        .and_then(Value::as_u64)
        .unwrap_or(items.len() as u64);
    Ok((items, total))
}

/// One page of `commits/{sha}/check-runs` as rollup `CheckRun` entries.
///
/// # Errors
/// Not JSON, or no `check_runs` array.
///
/// Test: `check_runs_and_statuses_become_rollup_entries`.
pub fn parse_check_runs(body: &str) -> anyhow::Result<(Vec<RollupEntry>, u64)> {
    let v: Value = serde_json::from_str(body).context("cannot parse the check-runs JSON")?;
    let (items, total) = list(&v, "check_runs")?;
    let entries = items
        .iter()
        .map(|r| {
            serde_json::from_value(json!({
                "__typename": "CheckRun",
                "name": r.get("name").cloned().unwrap_or(Value::Null),
                "status": upper(r, "status"),
                "conclusion": upper(r, "conclusion"),
                "startedAt": r.get("started_at").cloned().unwrap_or(Value::Null),
                "completedAt": r.get("completed_at").cloned().unwrap_or(Value::Null),
            }))
        })
        .collect::<Result<Vec<RollupEntry>, _>>()
        .context("a check run did not fit the rollup entry")?;
    Ok((entries, total))
}

/// One page of `commits/{sha}/status` as rollup `StatusContext` entries.
///
/// # Errors
/// Not JSON, or no `statuses` array.
///
/// Test: `check_runs_and_statuses_become_rollup_entries`.
pub fn parse_statuses(body: &str) -> anyhow::Result<(Vec<RollupEntry>, u64)> {
    let v: Value = serde_json::from_str(body).context("cannot parse the commit status JSON")?;
    let (items, total) = list(&v, "statuses")?;
    let entries = items
        .iter()
        .map(|s| {
            serde_json::from_value(json!({
                "__typename": "StatusContext",
                "context": s.get("context").cloned().unwrap_or(Value::Null),
                "state": upper(s, "state"),
                "startedAt": s.get("created_at").cloned().unwrap_or(Value::Null),
            }))
        })
        .collect::<Result<Vec<RollupEntry>, _>>()
        .context("a commit status did not fit the rollup entry")?;
    Ok((entries, total))
}

/// A page parser: one response body to its rollup entries and the list total.
type PageParser = fn(&str) -> anyhow::Result<(Vec<RollupEntry>, u64)>;

/// Every page of a list read; `true` when any page was fresh.
fn paged(
    path: &str,
    get: &mut dyn FnMut(&str) -> anyhow::Result<Fetched>,
    parse: PageParser,
) -> anyhow::Result<(Vec<RollupEntry>, bool)> {
    let mut all = Vec::new();
    let mut fresh = false;
    for page in 1..=PAGES_MAX {
        let got = get(&format!("{path}?per_page={PAGE_SIZE}&page={page}"))?;
        fresh |= got.is_fresh();
        let (entries, total) = parse(got.body()).with_context(|| format!("{path} page {page}"))?;
        let short = entries.len() < PAGE_SIZE;
        all.extend(entries);
        if short || all.len() as u64 >= total {
            return Ok((all, fresh));
        }
    }
    anyhow::bail!("{path}: more than {PAGES_MAX} pages; refusing to judge a truncated rollup")
}

/// One PR's [`PrSnapshot`] from REST reads only (#11233).
///
/// Why: the poll path must issue no GraphQL request, and must report the
/// same `state`, `head`, `base` and rollup the loop judged before.
/// What: `repos/{repo}/pulls/{pr}`; for an open PR, the head's
/// `check-runs` and combined `status`, every page, merged into one rollup.
/// A merged or closed PR skips the check reads. `fresh` is true when any read
/// came over the wire, false when every read was a 304.
///
/// # Errors
/// Any read failed or did not parse; nothing partial is returned.
///
/// Test: `rest_view_reads_only_rest_paths`, `rest_view_of_a_merged_pr_skips_the_checks`,
/// `a_pr_unchanged_on_every_path_is_not_fresh`.
pub fn rest_view(
    repo: &str,
    pr: u64,
    get: &mut dyn FnMut(&str) -> anyhow::Result<Fetched>,
) -> anyhow::Result<PrSnapshot> {
    let pull = get(&format!("repos/{repo}/pulls/{pr}"))?;
    let (state, head, base) = parse_rest_pull(pull.body())?;
    let mut snap = PrSnapshot {
        state,
        head,
        base,
        rollup: Vec::new(),
        fresh: pull.is_fresh(),
    };
    if snap.is_done() {
        return Ok(snap);
    }
    let commit = format!("repos/{repo}/commits/{}", snap.head);
    let (runs, runs_fresh) = paged(&format!("{commit}/check-runs"), get, parse_check_runs)?;
    let (statuses, status_fresh) = paged(&format!("{commit}/status"), get, parse_statuses)?;
    snap.fresh |= runs_fresh || status_fresh;
    snap.rollup = runs;
    snap.rollup.extend(statuses);
    Ok(snap)
}

#[cfg(test)]
#[path = "rest_tests.rs"]
mod tests;
