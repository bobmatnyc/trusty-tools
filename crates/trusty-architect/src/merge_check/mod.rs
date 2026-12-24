//! The daily merge-to-check job of `trusty-architect-sched` (#14154).
//!
//! Why: a merge sets `status:merged` and asks for no check, nothing reads the
//! label afterwards, and publishing a release removes it. The job gives every
//! merged issue one ledger task that stays until its check is proven.
//! What: `merge_check.mode` in `registry.json` is the one switch: `off` (the
//! default), `report` (print what a run would do, write nothing) or `on`.
//! [`MergeCheck::job`] puts the job into the scheduler's list; it starts
//! `trusty-architect-sched merge-check`, which calls [`run`]. For each
//! repository [`run`] first makes every GitHub read ([`read_repo`]) and only
//! then changes the ledger, so a failed read changes nothing there. It adds
//! `verify <owner>/<repo>#N` for a merged issue with no task, closes a task
//! whose issue is closed with evidence for each criterion ([`evidence`]), and
//! raises at most one list alert and one failure alert per UTC day
//! ([`report`]). It never writes to GitHub ([`github`]).
//! Test: `tests/merge_check.rs`.

mod evidence;
mod github;
mod ledger;
mod report;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use self::github::{Client, Issue, MAX_CHECKS, ReadError};
use self::ledger::{Key, Snapshot, Task};
use self::report::{Memory, OPEN, PENDING};
use crate::architect_config::{self, Config};
use crate::classify::alerts::iso;
use crate::clock::Clock;
use crate::gh_limit;
use crate::gh_session_track::cli::gh_env;
use crate::il::store::session_ok;
use crate::ledger::store::lock as lock_file;
use crate::sched::config::Job;
use crate::sched::slot::parse_iso;
use crate::sched::{Layout, config};

/// The builtin job's id in `runs.jsonl` and `sched-state.json`.
pub const JOB: &str = "merge-check";
/// Daily, 13:17 UTC.
const CRON: &str = "17 13 * * *";
/// Who a task goes to without a usable `ws/` label.
const ARCHITECT: &str = "architect";
/// A changed-issue read starts this long before the last one, for clock skew.
const OVERLAP_S: i64 = 3600;
/// A comment this long before the close still belongs to it.
const CLOSING_S: i64 = 3600;

/// How long a run waits for another one to end.
const LOCK_WAIT: Duration = Duration::from_secs(2);

/// `merge_check.mode`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// The job does not exist.
    #[default]
    Off,
    /// Print what a run would add, close and alert; write nothing.
    Report,
    /// Run.
    On,
}

/// `merge_check` in `registry.json`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeCheck {
    /// The switch.
    #[serde(default)]
    pub mode: Mode,
    /// `<owner>/<repo>` slugs; empty means the `repos` of `local/architect.json`.
    #[serde(default)]
    pub repos: Vec<String>,
}

/// True for `<owner>/<repo>` of GitHub's own characters, so it is safe in a path.
fn slug_ok(s: &str) -> bool {
    let part = |p: &str| {
        let chars = p
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c));
        chars && !p.is_empty() && !p.starts_with('.')
    };
    s.len() <= 100 && s.split_once('/').is_some_and(|(o, r)| part(o) && part(r))
}

impl MergeCheck {
    /// The configured repositories that are no slug.
    pub fn bad_repos(&self) -> impl Iterator<Item = &String> {
        self.repos.iter().filter(|r| !slug_ok(r))
    }

    /// The scheduler job, `None` when off. `origin` is the config file, passed
    /// on so the child reads the switch the scheduler read.
    ///
    /// Test: `switch_off_does_nothing`, `switch_on_runs_the_builtin_job_once_a_day`.
    pub fn job(&self, origin: &Path) -> Option<Job> {
        if self.mode == Mode::Off {
            return None;
        }
        let origin = std::path::absolute(origin).unwrap_or_else(|_| origin.to_owned());
        let origin = origin.display().to_string();
        // The child runs in the Architect root, so `.` is the scheduler's own root.
        let argv = [
            "trusty-architect-sched",
            JOB,
            "--root",
            ".",
            "--config",
            &origin,
        ];
        let env = [
            "GH_CONFIG_DIR",
            "GH_COOLDOWN_FILE",
            "SUPERVISOR_INBOX_DIR",
            "DATG_SESSION",
            "DATG_STATE_DIR",
            "TMPDIR",
        ];
        Some(Job {
            id: JOB.to_owned(),
            title: "Merged issues without a check".to_owned(),
            owner: ARCHITECT.to_owned(),
            kind: Some("script".to_owned()),
            script: Some(config::ScriptSpec {
                argv: argv.map(str::to_owned).to_vec(),
            }),
            agent: None,
            schedule: config::Schedule {
                cron: Some(CRON.to_owned()),
                ..config::Schedule::default()
            },
            enabled: true,
            reason: None,
            daily_cap: 1,
            managed_by: None,
            check: None,
            timeout_s: None,
            overlap: None,
            cwd: None,
            env: env.map(str::to_owned).to_vec(),
        })
    }
}

/// What one repository's reads say to do.
struct Plan {
    repo: String,
    /// `(repo, number, owner)` of the tasks to add.
    add: Vec<(String, u64, String)>,
    close: Vec<Task>,
    /// What each tracked issue's state is now.
    marks: BTreeMap<String, String>,
    /// Merged and open, with only an archived task.
    reopened: Vec<Key>,
    /// Where the next changed-issue read starts.
    cursor: String,
}

/// One run's inputs.
struct Run<'a> {
    layout: &'a Layout,
    clock: &'a dyn Clock,
    env: &'a [(String, String)],
    now: i64,
}

/// The session of the first `ws/` label that is a plain name, else the Architect.
fn owner(issue: &Issue) -> String {
    let ws = issue
        .labels
        .iter()
        .filter_map(|l| l.name.strip_prefix("ws/"));
    ws.into_iter()
        .find(|s| session_ok(s))
        .unwrap_or(ARCHITECT)
        .to_owned()
}

/// The mark of a closed issue: `None` when its evidence covers every criterion.
///
/// Why: a task clears on evidence, not on the close; see [`evidence`].
/// What: counts the requests it makes in `used`. Only comments of the
/// repository's own people from [`CLOSING_S`] before the close on are read.
/// Test: `evidence_from_an_outsider_an_old_comment_or_a_later_failure_does_not_count`,
/// `not_planned_close_keeps_its_task`.
fn judge(
    client: &Client<'_>,
    env: &[(String, String)],
    repo: &str,
    issue: &Issue,
    used: &mut usize,
) -> Result<Option<String>, ReadError> {
    let doubt = |why: &str| Ok(Some(format!("closed without evidence: {why}")));
    if issue.state_reason.as_deref() != Some("completed") {
        return doubt("not closed as completed");
    }
    let criteria = match evidence::criteria(issue.body.as_deref().unwrap_or("")) {
        Ok(c) => c,
        Err(why) => return doubt(&format!("{why}; needs a person")),
    };
    let Some(closed) = issue.closed_at.as_deref().and_then(parse_iso) else {
        return Err(ReadError::Partial(format!(
            "#{} has no close time",
            issue.number
        )));
    };
    *used += 1;
    let since = iso((closed - CLOSING_S) as f64);
    let Some(rows) = client.comments(env, repo, issue.number, &since)? else {
        return doubt("over 100 closing comments; needs a person");
    };
    let mut texts = Vec::new();
    for c in &rows {
        let at = parse_iso(&c.created_at)
            .ok_or_else(|| ReadError::Partial("a comment has no time".to_owned()))?;
        let ours = ["OWNER", "MEMBER", "COLLABORATOR"].contains(&c.author_association.as_str());
        if ours && at >= closed - CLOSING_S {
            texts.push((at, c.body.as_deref().unwrap_or("")));
        }
    }
    texts.sort_by_key(|(at, _)| *at);
    let texts: Vec<&str> = texts.into_iter().map(|(_, t)| t).collect();
    let open = evidence::uncovered(&criteria, &texts);
    if open.is_empty() {
        return Ok(None);
    }
    let open: Vec<String> = open.iter().map(usize::to_string).collect();
    doubt(&format!("criterion {}; needs a person", open.join(", ")))
}

/// Every read of one repository, and what follows from it. Changes nothing.
///
/// Why: a repository is changed only when all its reads are whole.
/// What: reads the merged issues, then what changed since the last run. A
/// tracked issue in neither keeps its last mark, so an unchanged backlog costs
/// no request. One with no mark, or one the last run had no request left for,
/// is read alone; past [`MAX_CHECKS`] requests it is [`PENDING`].
/// Test: `github_read_errors_change_nothing_and_alert`,
/// `a_backfill_of_180_issues_stays_inside_the_request_bound`,
/// `a_task_stays_open_when_the_label_is_gone`.
fn read_repo(
    client: &Client<'_>,
    env: &[(String, String)],
    repo: &str,
    snap: &Snapshot,
    memory: &Memory,
    now: i64,
) -> Result<Plan, ReadError> {
    let merged = client.merged(env, repo)?;
    let start = iso((now - OVERLAP_S) as f64);
    let lower = repo.to_lowercase();
    let since = memory.cursors.get(&lower).unwrap_or(&start);
    let changed = client.changed(env, repo, since)?;
    let cursor = match changed.issues.last().filter(|_| changed.behind) {
        Some(last) if parse_iso(&last.updated_at).is_some() => last.updated_at.clone(),
        Some(_) => return Err(ReadError::Partial("a changed issue has no time".to_owned())),
        None => start.clone(),
    };
    let changed: HashMap<u64, Issue> = changed.issues.into_iter().map(|i| (i.number, i)).collect();
    let mut plan = Plan {
        repo: lower.clone(),
        add: Vec::new(),
        close: Vec::new(),
        marks: BTreeMap::new(),
        reopened: Vec::new(),
        cursor,
    };
    let live: HashSet<&Key> = snap.live.iter().map(|t| &t.key).collect();
    let mut open = HashSet::new();
    for issue in &merged {
        let key = Key::new(repo, issue.number);
        if !open.insert(key.clone()) {
            continue;
        }
        plan.marks.insert(key.to_string(), OPEN.to_owned());
        if live.contains(&key) {
            continue;
        }
        if snap.archived.contains(&key) {
            plan.reopened.push(key);
        } else {
            plan.add.push((repo.to_owned(), issue.number, owner(issue)));
        }
    }
    let mut used = 0;
    for task in snap.live.iter().filter(|t| t.key.repo == lower) {
        let name = task.key.to_string();
        if open.contains(&task.key) {
            continue;
        }
        let last = memory.marks.get(&name).filter(|m| *m != PENDING);
        let seen = changed.get(&task.key.n);
        if let (None, Some(last)) = (seen, last) {
            plan.marks.insert(name, last.clone());
            continue;
        }
        if used + 2 > MAX_CHECKS {
            plan.marks.insert(name, PENDING.to_owned());
            continue;
        }
        let single;
        let issue = match seen {
            Some(issue) => issue,
            None => {
                used += 1;
                single = match client.issue(env, repo, task.key.n) {
                    Ok(issue) => issue,
                    Err(ReadError::Missing(_)) => {
                        let mark = "the issue cannot be found; needs a person";
                        plan.marks.insert(name, mark.to_owned());
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                &single
            }
        };
        let mark = match issue.state.as_str() {
            "open" => Some(OPEN.to_owned()),
            "closed" => judge(client, env, repo, issue, &mut used)?,
            other => return Err(ReadError::Partial(format!("issue state {other:?}"))),
        };
        match mark {
            Some(mark) => drop(plan.marks.insert(name, mark)),
            None => plan.close.push(task.clone()),
        }
    }
    Ok(plan)
}

impl Run<'_> {
    fn var(&self, name: &str) -> Option<String> {
        let hit = self.env.iter().find(|(k, _)| k == name);
        hit.map(|(_, v)| v.clone())
    }

    /// The repositories to read and the config their accounts come from.
    fn repos(&self, cfg: &MergeCheck) -> Result<(Vec<String>, Config), String> {
        let config =
            architect_config::load(&self.layout.root, &|k| self.var(k)).map_err(|e| e.0)?;
        let mut repos = cfg.repos.clone();
        if repos.is_empty() {
            repos = config.repos.iter().map(|(_, r)| r.slug.clone()).collect();
        }
        if let Some(bad) = repos.iter().find(|r| !slug_ok(r)) {
            return Err(format!("{bad:?} is not an <owner>/<repo>"));
        }
        let mut seen = HashSet::new();
        repos.retain(|r| seen.insert(r.to_lowercase()));
        if repos.is_empty() {
            return Err("no repository is configured".to_owned());
        }
        Ok((repos, config))
    }

    /// Reads every repository; a failed one is a line in `failed`.
    fn plans(
        &self,
        cfg: &MergeCheck,
        snap: &Snapshot,
        memory: &Memory,
        failed: &mut Vec<String>,
    ) -> Vec<Plan> {
        let stamp = gh_limit::stamp_path(&self.layout.root, &|k| self.var(k));
        match gh_limit::skip_line("GitHub reads", self.now as f64, &stamp) {
            Ok(None) => {}
            Ok(Some(held)) => {
                failed.push(held);
                return Vec::new();
            }
            Err(e) => {
                failed.push(format!("cooldown stamp: {e}"));
                return Vec::new();
            }
        }
        let (repos, config) = match self.repos(cfg) {
            Ok(r) => r,
            Err(e) => {
                failed.push(e);
                return Vec::new();
            }
        };
        let client = Client::new(self.clock);
        let mut out = Vec::new();
        for repo in repos {
            let read = gh_env(&config, &repo, self.env)
                .map_err(ReadError::Failed)
                .and_then(|env| read_repo(&client, &env, &repo, snap, memory, self.now));
            match read {
                Ok(plan) => out.push(plan),
                Err(e) => failed.push(format!("{repo}: {e}")),
            }
        }
        out
    }

    /// `mode: report`: the run's plan as text, nothing written.
    fn report(&self, cfg: &MergeCheck) -> Result<String, String> {
        let memory = Memory::load(&self.layout.merge_check())?;
        let paths = ledger::paths(&self.layout.root, &|k| self.var(k))?;
        let mut snap = ledger::read(&paths)?;
        let mut failed = Vec::new();
        let plans = self.plans(cfg, &snap, &memory, &mut failed);
        let (mut next, mut adds, mut closes) = (memory, 0, 0);
        for plan in plans {
            adds += plan.add.len();
            closes += plan.close.len();
            for (repo, n, to) in &plan.add {
                snap.live.push(Task::new(Key::new(repo, *n), to, self.now));
            }
            let gone: HashSet<&str> = plan.close.iter().map(|t| t.id.as_str()).collect();
            snap.live
                .retain(|t| t.id.is_empty() || !gone.contains(t.id.as_str()));
            next.take(plan);
        }
        let list = report::entries(&snap, &next, self.now);
        let mut out = format!(
            "report only, nothing written\nwould add {adds} task(s)\nwould close {closes} task(s)\n"
        );
        out += &format!(
            "would alert on {} issue(s)\n{}",
            list.len(),
            report::text(&list)
        );
        for f in &failed {
            out += &format!("failed: {f}\n");
        }
        if failed.is_empty() { Ok(out) } else { Err(out) }
    }

    /// `mode: on`; returns the summary, with the failures in `failed`.
    fn live(&self, cfg: &MergeCheck, failed: &mut Vec<String>) -> Result<String, String> {
        let lock = self.layout.merge_check_lock();
        // This guard is free at its drop even while a forked child has a copy (#12183).
        let _held = lock_file(&lock, Some(LOCK_WAIT)).map_err(|e| e.to_string())?;
        let mut memory = Memory::load(&self.layout.merge_check())?;
        let paths = ledger::paths(&self.layout.root, &|k| self.var(k))?;
        let snap = ledger::read(&paths)?;
        let (mut adds, mut closes) = (0, 0);
        for mut plan in self.plans(cfg, &snap, &memory, failed) {
            let wrote = ledger::add(&paths, self.clock, &plan.add).and_then(|()| {
                plan.close
                    .iter()
                    .try_for_each(|t| ledger::close(&paths, self.clock, t))
            });
            if let Err(e) = wrote {
                // Nothing of this repository is remembered, so the next run repeats it.
                failed.push(format!("{}: ledger: {e}", plan.repo));
                continue;
            }
            adds += plan.add.len();
            closes += plan.close.len();
            plan.close.clear();
            memory.take(plan);
        }
        // The ledger as it is now: a partly written batch is listed too.
        let snap = ledger::read(&paths)?;
        let list = report::entries(&snap, &memory, self.now);
        let sent = report::raise(self.layout, &mut memory, &list, self.now)?;
        memory.keep(&snap);
        memory.save(&self.layout.merge_check())?;
        Ok(format!(
            "added {adds} task(s), closed {closes}, listed {}, alert {}\n",
            list.len(),
            if sent { "raised" } else { "not raised" }
        ))
    }
}

/// Runs the job once: its stdout and exit code (1 when anything failed).
///
/// Why: a failure must never look like a quiet day.
/// What: `off` returns at once. Any failure is in the text, in the exit code
/// and, in mode `on`, in one failure alert per day.
/// Test: `tests/merge_check.rs`.
pub fn run(
    cfg: &MergeCheck,
    layout: &Layout,
    env: &[(String, String)],
    clock: &dyn Clock,
) -> (String, i32) {
    let run = Run {
        layout,
        clock,
        env,
        now: clock.now_unix().floor() as i64,
    };
    match cfg.mode {
        Mode::Off => ("merge-check is off\n".to_owned(), 0),
        Mode::Report => match run.report(cfg) {
            Ok(out) => (out, 0),
            Err(out) => (format!("{}\n", out.trim_end()), 1),
        },
        Mode::On => {
            let mut failed = Vec::new();
            let mut out = run.live(cfg, &mut failed).unwrap_or_else(|e| {
                failed.push(e);
                String::new()
            });
            if failed.is_empty() {
                return (out, 0);
            }
            for f in &failed {
                out += &format!("failed: {f}\n");
            }
            if let Err(e) = report::raise_failure(layout, &failed, run.now) {
                out += &format!("failed: {e}\n");
            }
            (out, 1)
        }
    }
}
