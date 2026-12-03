//! `gh_json`, the rate-limit backoff and the GraphQL budget.
//!
//! Why: every gh call of the refresh goes through one gate that refuses to
//! call while a rate-limit reset lies ahead or the GraphQL allowance is used.
//! What: [`GhRunner`] is the injected process seam ([`SystemGh`] in
//! production); `RATE_LIMIT` and `RATE_RESET` are written by hand (the crate
//! carries no regex engine, Cargo.toml #9171 A1).
//! Test: `refresh_matches_python_goldens` (cases `gh_json`, `gql_budget`,
//! `gql_hour`, `rate_reset_at`, `backoff`, `raises`).

use std::process::Command;
use std::time::Duration;

use super::pool::Inner;
use super::{GH_TIMEOUT_S, GQL_CMDS, GQL_HOUR_MAX, GQL_RUN_MAX, RATE_FALLBACK_S};
use crate::process::{RunFailure, run_bounded_group};
use crate::pyjson_load::{PyValue, loads};
use crate::pystr::{
    contains_ci, digit_value, is_digit, is_space, is_word, py_repr, starts_with_ci, strip,
};
use crate::pystrptime::strptime;

/// One gh invocation: the arguments after `gh` and the config directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhCall {
    /// The arguments after `gh`, `-R <repo>` included unless an `api` call.
    pub argv: Vec<String>,
    /// The repo the call is for.
    pub repo: String,
    /// `GH_CONFIG_DIR` for the call; `GH_TOKEN` and `GITHUB_TOKEN` are never passed.
    pub config_dir: String,
    /// The bound on the call.
    pub timeout_s: u64,
}

/// What one gh invocation came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GhOutcome {
    /// gh exited (a signal reads as the negative signal number).
    Exit {
        /// The exit code.
        code: i32,
        /// stdout, as text.
        stdout: String,
        /// stderr, as text.
        stderr: String,
    },
    /// The bound passed; the process was killed.
    Timeout,
    /// gh could not be started: Python's `repr` of the `OSError`.
    Os(String),
}

/// Runs gh read-only. Implementations must never read stdin or print a token.
pub trait GhRunner: Send + Sync {
    /// Runs one call to completion or its bound.
    fn run(&self, call: &GhCall) -> GhOutcome;
}

/// The real gh: stdin closed, its own process group, the group killed at the bound.
/// Test: trusty-crate-contracts `tests/build_refresh_gh.rs` (system_gh_kills_the_group_at_the_bound,
/// system_gh_filters_tokens_and_maps_exits).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemGh;

impl GhRunner for SystemGh {
    fn run(&self, call: &GhCall) -> GhOutcome {
        use std::os::unix::process::ExitStatusExt;
        let mut cmd = Command::new("gh");
        cmd.args(&call.argv).env_clear();
        cmd.envs(
            std::env::vars()
                .filter(|(k, _)| k != "GH_TOKEN" && k != "GITHUB_TOKEN" && k != "GH_CONFIG_DIR"),
        );
        cmd.env("GH_CONFIG_DIR", &call.config_dir);
        match run_bounded_group(cmd, Duration::from_secs(call.timeout_s)) {
            Ok(done) => GhOutcome::Exit {
                code: done
                    .status
                    .code()
                    .or_else(|| done.status.signal().map(|s| -s))
                    .unwrap_or(-1),
                stdout: String::from_utf8_lossy(&done.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&done.stderr).into_owned(),
            },
            Err(RunFailure::Timeout) => GhOutcome::Timeout,
            Err(RunFailure::Spawn(e) | RunFailure::Wait(e)) => GhOutcome::Os(os_error_repr(&e)),
        }
    }
}

/// Python's `repr` of the `OSError` an `io::Error` stands for.
pub(crate) fn os_error_repr(e: &std::io::Error) -> String {
    let Some(errno) = e.raw_os_error() else {
        return format!("OSError({})", py_repr(&e.to_string()));
    };
    let class = match errno {
        libc::ENOENT => "FileNotFoundError",
        libc::EACCES | libc::EPERM => "PermissionError",
        _ => "OSError",
    };
    let text = std::io::Error::from_raw_os_error(errno).to_string();
    let msg = text.split(" (os error").next().unwrap_or(&text);
    format!("{class}({errno}, {})", py_repr(msg))
}

/// `time.strftime("%H:%M:%SZ", time.gmtime(t))`.
pub(crate) fn hms(t: f64) -> String {
    let s = (t.floor() as i64).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}Z", s / 3600, s / 60 % 60, s % 60)
}

/// The prefix alternatives of `RATE_RESET`, in the regex's order.
const RESET_PREFIXES: [&str; 7] = [
    "resets at",
    "reset at",
    "reset at",
    "retry after",
    "try again in",
    "try again after",
    "try again at",
];
/// The unit alternatives of `RATE_RESET`'s relative form, in order.
const UNITS: [&str; 6] = ["s", "sec", "seconds", "m", "min", "minutes"];

fn digits_at(t: &[char], i: usize) -> usize {
    t[i.min(t.len())..]
        .iter()
        .take_while(|c| is_digit(**c))
        .count()
}

fn spaces_at(t: &[char], i: usize) -> usize {
    t[i.min(t.len())..]
        .iter()
        .take_while(|c| is_space(**c))
        .count()
}

/// The length of `RATE_RESET`'s value group matched at `t[0..]`.
fn value_len(t: &[char]) -> Option<usize> {
    if digits_at(t, 0) >= 10 {
        return Some(10);
    }
    let shape = "dddd-dd-ddTdd:dd:ddZ";
    let iso = t.len() >= shape.len()
        && shape.chars().zip(t).all(|(p, c)| match p {
            'd' => is_digit(*c),
            'T' | 'Z' => c.eq_ignore_ascii_case(&p),
            p => *c == p,
        });
    if iso {
        return Some(shape.len());
    }
    let n = digits_at(t, 0);
    if n == 0 {
        return None;
    }
    let q = n + spaces_at(t, n);
    UNITS.iter().find_map(|u| {
        let end = q + u.len();
        (starts_with_ci(&t[q..], u) && (end >= t.len() || !is_word(t[end]))).then_some(end)
    })
}

/// `RATE_RESET.search(err).group(1)`.
fn reset_value(t: &[char]) -> Option<&[char]> {
    for i in 0..t.len() {
        for pre in RESET_PREFIXES {
            if !starts_with_ci(&t[i..], pre) {
                continue;
            }
            let mut q = i + pre.len();
            q += spaces_at(t, q);
            if q < t.len() && matches!(t[q], ':' | '=') {
                q += 1;
            }
            q += spaces_at(t, q);
            if let Some(n) = value_len(&t[q..]) {
                return Some(&t[q..q + n]);
            }
        }
    }
    None
}

fn digits_f64(t: &[char]) -> f64 {
    t.iter()
        .map_while(|c| digit_value(*c))
        .fold(0.0, |a, d| a * 10.0 + f64::from(d))
}

/// `rate_reset_at(err, now)`: epoch seconds at which a rate-limit error says
/// the quota returns; `now + RATE_FALLBACK_S` when it names none.
///
/// Why: a refused gh call must not be retried before GitHub's reset.
/// What: the first `resets at|reset at|retry after|try again in|after|at`
/// followed by a 10-digit epoch, an ISO time or `N s|sec|seconds|m|min|minutes`.
/// `None` where the script returns `None`: an ISO time that does not parse.
/// Test: `refresh_matches_python_goldens` (case `rate_reset_at`).
pub fn rate_reset_at(err: &str, now: f64) -> Option<f64> {
    let t: Vec<char> = err.chars().collect();
    let Some(v) = reset_value(&t) else {
        return Some(now + RATE_FALLBACK_S);
    };
    if v.len() == 10 && v.iter().all(|c| is_digit(*c)) {
        return Some(digits_f64(v));
    }
    let text: String = v.iter().collect();
    if v.first().is_some_and(|c| is_digit(*c)) && text.contains('T') {
        let ascii = crate::pystr::ascii_digits(&text);
        return strptime(&ascii, "%Y-%m-%dT%H:%M:%SZ").map(|(us, _)| us as f64 / 1e6);
    }
    let low = text.to_lowercase();
    let low = crate::pystr::rstrip(&low);
    let per = if ["m", "min", "minutes"].iter().any(|u| low.ends_with(u)) {
        60.0
    } else {
        1.0
    };
    Some(now + digits_f64(v) * per)
}

/// The raise `max(_rate["until"], None)` makes when a reset time does not parse.
const RESET_TYPE_ERROR: &str =
    "TypeError(\"'>' not supported between instances of 'NoneType' and 'float'\")";

fn num(v: &PyValue) -> Option<f64> {
    match v {
        PyValue::Bool(b) => Some(f64::from(u8::from(*b))),
        v => super::super::as_f64(v),
    }
}

impl Inner {
    /// `backing_off(now)`.
    pub(crate) fn backing_off(&self, now: f64) -> bool {
        now < self.lock().rate_until
    }

    /// `gql_room(now)`: drops calls older than an hour, then the smaller allowance.
    pub(crate) fn gql_room(&self, now: f64) -> usize {
        let mut st = self.lock();
        st.gql_calls
            .retain(|t| num(t).is_some_and(|t| now - t < 3600.0));
        GQL_HOUR_MAX
            .saturating_sub(st.gql_calls.len())
            .min(GQL_RUN_MAX.saturating_sub(st.gql_run))
    }

    /// `gql_spend(now)`: takes one call from the allowance; `false` when none is left.
    pub(crate) fn gql_spend(&self, now: f64) -> bool {
        if self.gql_room(now) == 0 {
            return false;
        }
        let mut st = self.lock();
        st.gql_calls.push(PyValue::Float(now));
        st.gql_run += 1;
        true
    }

    /// `gh_json(repo, args, api=api, errs=errs)`: parsed JSON, or `None` with
    /// the reason appended to `errs`.
    ///
    /// # Errors
    /// The `repr` of what the script raises: a rate-limit reset time that
    /// does not parse.
    pub(crate) fn gh_json(
        &self,
        repo: &str,
        args: &[String],
        api: bool,
        errs: &mut Vec<String>,
    ) -> Result<Option<PyValue>, String> {
        let head = args.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
        if self.backing_off(self.now()) {
            let until = self.lock().rate_until;
            errs.push(format!(
                "{repo} {head}: paused, gh rate limit until {}",
                hms(until)
            ));
            return Ok(None);
        }
        let gql = args.first().is_some_and(|a| GQL_CMDS.contains(&a.as_str()));
        if gql && !self.gql_spend(self.now()) {
            errs.push(format!("{repo} {head}: paused, GraphQL call budget used"));
            return Ok(None);
        }
        let mut argv = args.to_vec();
        if !api {
            argv.extend(["-R".to_owned(), repo.to_owned()]);
        }
        let call = GhCall {
            argv,
            repo: repo.to_owned(),
            config_dir: self.rig.gh_dirs.for_repo(repo).to_owned(),
            timeout_s: GH_TIMEOUT_S,
        };
        let why = match self.gh.run(&call) {
            GhOutcome::Timeout => format!("timeout after {GH_TIMEOUT_S}s"),
            GhOutcome::Os(r) => r.chars().take(160).collect(),
            GhOutcome::Exit { code, stderr, .. } if code != 0 => {
                let text: String = strip(&stderr).chars().take(160).collect();
                let mut why = format!("gh exit {code}: {text}");
                if contains_ci(&stderr.chars().collect::<Vec<_>>(), "rate limit") {
                    let reset = rate_reset_at(&stderr, self.now())
                        .ok_or_else(|| RESET_TYPE_ERROR.to_owned())?;
                    let until = {
                        let mut st = self.lock();
                        if reset > st.rate_until {
                            st.rate_until = reset;
                        }
                        st.rate_until
                    };
                    why.push_str(&format!(" (build paused until {})", hms(until)));
                }
                why
            }
            GhOutcome::Exit { stdout, .. } => {
                if strip(&stdout).is_empty() {
                    return Ok(Some(PyValue::List(Vec::new())));
                }
                match loads(&stdout) {
                    Ok(v) => return Ok(Some(v)),
                    Err(e) => format!("JSONDecodeError({})", py_repr(&e.py_str()))
                        .chars()
                        .take(160)
                        .collect(),
                }
            }
        };
        let msg = format!("{repo} {head}: {why}");
        tracing::warn!(target: "build", "{msg}");
        errs.push(msg);
        Ok(None)
    }
}
