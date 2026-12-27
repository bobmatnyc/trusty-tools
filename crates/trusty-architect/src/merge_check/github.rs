//! The job's GitHub client: reads only, bounded, and never a guess.
//!
//! Why: the job must not write to GitHub, and an empty answer after an error
//! must not read as "no merged issues" (#14154).
//! What: [`Client::get`] is the only request there is: `gh api --method GET -i
//! <path>`, one path and no field or input flag. A failed call, a status other
//! than 200, a body that is not a list of whole rows, or a short page that
//! says another follows is a [`ReadError`]. A rate limit stops every later
//! request of the run. One run makes at most [`MAX_REQUESTS`] requests: per
//! repository [`MERGED_PAGES`] pages of merged issues, [`CHANGED_PAGES`] pages
//! of issues changed since the last run and [`MAX_CHECKS`] requests for single
//! issues, their closing comments and their events; what is left waits for the next run.
//! Test: `the_job_makes_no_github_write`,
//! `github_read_errors_change_nothing_and_alert`,
//! `a_partial_page_changes_nothing_and_alerts`,
//! `a_rate_limit_stops_the_run_and_alerts`,
//! `a_backfill_of_180_issues_stays_inside_the_request_bound`.

use std::cell::{Cell, RefCell};

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::clock::Clock;
use crate::gh_session_track::gh::gh_text;
use crate::sched::slot::parse_iso;

/// The most requests one run makes, over every repository.
pub(crate) const MAX_REQUESTS: usize = 165;
/// The most pages of open merged issues read per repository.
pub(crate) const MERGED_PAGES: usize = 5;
/// The most pages of changed issues read per repository and run.
pub(crate) const CHANGED_PAGES: usize = 10;
/// The most single-issue, comment and event requests per repository and run.
pub(crate) const MAX_CHECKS: usize = 40;
/// Rows on a full page.
const PER_PAGE: usize = 100;
/// No request starts later than this into the run; with one call's own 120 s
/// bound the run ends inside the scheduler's 600 s limit.
const START_WITHIN_S: f64 = 400.0;

/// Why a read gave no answer.
#[derive(Debug, Clone, thiserror::Error)]
pub(crate) enum ReadError {
    /// GitHub refused the call for its rate, now or earlier in this run.
    #[error("rate limit: {0}")]
    RateLimited(String),
    /// The reply is cut, malformed or not the whole answer.
    #[error("partial reply: {0}")]
    Partial(String),
    /// The one issue asked for does not exist (any more).
    #[error("not found: {0}")]
    Missing(String),
    /// Any other failure.
    #[error("{0}")]
    Failed(String),
}

/// A label row.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Label {
    pub(crate) name: String,
}

/// An issue row. The listed endpoints return pull requests too.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Issue {
    pub(crate) number: u64,
    pub(crate) state: String,
    pub(crate) labels: Vec<Label>,
    pub(crate) updated_at: String,
    pub(crate) body: Option<String>,
    pub(crate) closed_at: Option<String>,
    pub(crate) state_reason: Option<String>,
    #[serde(default)]
    pub(crate) pull_request: Option<serde::de::IgnoredAny>,
}

/// A comment row.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Comment {
    pub(crate) created_at: String,
    pub(crate) author_association: String,
    pub(crate) body: Option<String>,
}

/// An event row of an issue.
#[derive(Debug, Clone, Deserialize)]
struct Event {
    event: String,
    created_at: String,
}

/// When an issue was last reopened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reopened {
    Never,
    /// Unix seconds.
    At(i64),
    /// Its events do not fit one page.
    Unknown,
}

/// The changed issues of one read.
pub(crate) struct Changed {
    pub(crate) issues: Vec<Issue>,
    /// Pages were left unread; the next run goes on from the last row.
    pub(crate) behind: bool,
}

/// One run's client; see the module doc.
pub(crate) struct Client<'a> {
    clock: &'a dyn Clock,
    started: f64,
    used: Cell<usize>,
    limited: RefCell<Option<String>>,
}

impl<'a> Client<'a> {
    pub(crate) fn new(clock: &'a dyn Clock) -> Self {
        Self {
            clock,
            started: clock.now_unix(),
            used: Cell::new(0),
            limited: RefCell::new(None),
        }
    }

    /// One GET: the decoded body, and whether another page follows.
    fn get<T: DeserializeOwned>(
        &self,
        env: &[(String, String)],
        path: &str,
    ) -> Result<(T, bool), ReadError> {
        if let Some(why) = self.limited.borrow().as_ref() {
            return Err(ReadError::RateLimited(why.clone()));
        }
        if self.used.get() >= MAX_REQUESTS {
            let why = format!("the run's {MAX_REQUESTS} requests are used");
            return Err(ReadError::Failed(why));
        }
        if self.clock.now_unix() - self.started > START_WITHIN_S {
            return Err(ReadError::Failed("the run's time is used".to_owned()));
        }
        self.used.set(self.used.get() + 1);
        let argv = ["api", "--method", "GET", "-i", path].map(str::to_owned);
        let text = gh_text(&argv, env).map_err(|e| {
            if e.to_lowercase().contains("rate limit") || e.contains("HTTP 429") {
                *self.limited.borrow_mut() = Some(e.clone());
                return ReadError::RateLimited(e);
            }
            if e.contains("HTTP 404") || e.contains("HTTP 410") {
                return ReadError::Missing(e);
            }
            ReadError::Failed(e)
        })?;
        let (head, body) = text
            .split_once("\n\n")
            .ok_or_else(|| ReadError::Partial("no HTTP header".to_owned()))?;
        let status = head.split_whitespace().nth(1).unwrap_or("");
        if !head.starts_with("HTTP/") || status != "200" {
            return Err(ReadError::Partial(format!("HTTP status {status:?}")));
        }
        let next = head.lines().any(|l| {
            let l = l.to_ascii_lowercase();
            l.starts_with("link:") && l.contains("rel=\"next\"")
        });
        // The position only: serde's message can quote the untrusted reply.
        let value = serde_json::from_str(body).map_err(|e| {
            ReadError::Partial(format!("not the expected JSON at column {}", e.column()))
        })?;
        Ok((value, next))
    }

    /// Up to `max` pages of `path`, and whether more follow.
    fn pages(
        &self,
        env: &[(String, String)],
        path: &str,
        max: usize,
    ) -> Result<(Vec<Issue>, bool), ReadError> {
        let mut out = Vec::new();
        for page in 1..=max {
            let (rows, next): (Vec<Issue>, bool) =
                self.get(env, &format!("{path}&per_page={PER_PAGE}&page={page}"))?;
            if next && rows.len() < PER_PAGE {
                let why = format!("page {page} has {} rows and a next page", rows.len());
                return Err(ReadError::Partial(why));
            }
            out.extend(rows);
            if !next {
                return Ok((out, false));
            }
        }
        Ok((out, true))
    }

    /// Every open `status:merged` issue of `repo`.
    ///
    /// # Errors
    /// Any failed page; more than [`MERGED_PAGES`] pages; a row the filter
    /// should have left out.
    pub(crate) fn merged(
        &self,
        env: &[(String, String)],
        repo: &str,
    ) -> Result<Vec<Issue>, ReadError> {
        let path = format!(
            "repos/{repo}/issues?state=open&labels=status:merged&sort=created&direction=asc"
        );
        let (mut rows, more) = self.pages(env, &path, MERGED_PAGES)?;
        if more {
            let why = format!("more than {MERGED_PAGES} pages of merged issues");
            return Err(ReadError::Partial(why));
        }
        let fits =
            |i: &Issue| i.state == "open" && i.labels.iter().any(|l| l.name == "status:merged");
        if let Some(odd) = rows.iter().find(|i| !fits(i)) {
            let why = format!("#{} is not an open merged issue", odd.number);
            return Err(ReadError::Partial(why));
        }
        rows.retain(|i| i.pull_request.is_none());
        Ok(rows)
    }

    /// The issues of `repo` changed since `since`, oldest change first.
    ///
    /// # Errors
    /// Any failed page.
    pub(crate) fn changed(
        &self,
        env: &[(String, String)],
        repo: &str,
        since: &str,
    ) -> Result<Changed, ReadError> {
        let path =
            format!("repos/{repo}/issues?state=all&since={since}&sort=updated&direction=asc");
        let (issues, behind) = self.pages(env, &path, CHANGED_PAGES)?;
        Ok(Changed { issues, behind })
    }

    /// One issue.
    ///
    /// # Errors
    /// [`ReadError::Missing`] for a 404 or 410; any other failure.
    pub(crate) fn issue(
        &self,
        env: &[(String, String)],
        repo: &str,
        n: u64,
    ) -> Result<Issue, ReadError> {
        Ok(self.get(env, &format!("repos/{repo}/issues/{n}"))?.0)
    }

    /// The comments of issue `n` changed since `since`, oldest first; `None`
    /// when they do not fit one page.
    ///
    /// # Errors
    /// Any failure.
    pub(crate) fn comments(
        &self,
        env: &[(String, String)],
        repo: &str,
        n: u64,
        since: &str,
    ) -> Result<Option<Vec<Comment>>, ReadError> {
        let path = format!("repos/{repo}/issues/{n}/comments?since={since}&per_page={PER_PAGE}");
        let (rows, next) = self.get(env, &path)?;
        Ok((!next).then_some(rows))
    }

    /// When issue `n` was last reopened.
    ///
    /// # Errors
    /// Any failure; a reopening without a time.
    pub(crate) fn reopened(
        &self,
        env: &[(String, String)],
        repo: &str,
        n: u64,
    ) -> Result<Reopened, ReadError> {
        let path = format!("repos/{repo}/issues/{n}/events?per_page={PER_PAGE}");
        let (rows, next): (Vec<Event>, bool) = self.get(env, &path)?;
        if next {
            return Ok(Reopened::Unknown);
        }
        let mut last = Reopened::Never;
        for e in rows.iter().filter(|e| e.event == "reopened") {
            let at = parse_iso(&e.created_at)
                .ok_or_else(|| ReadError::Partial("an event has no time".to_owned()))?;
            last = match last {
                Reopened::At(t) => Reopened::At(t.max(at)),
                _ => Reopened::At(at),
            };
        }
        Ok(last)
    }
}
