//! `tm pr queue-check --batch <file>`: which PRs enter a merge batch (#14240).
//!
//! Why: the batch list was made by hand from the same reads every time, and a
//! fact read at another commit than the scanned one is easy to miss.
//! What: [`run`] reads the input file, then GitHub, then does trial merges in
//! a scratch repository, and prints the members in order and one reason per
//! excluded PR. With `--replay` the facts come from a file ([`replay`]) and
//! [`decide`] does the rest the same way. It writes nothing to GitHub or to the
//! checkout. It fails closed: every read error propagates, and the list is
//! printed only after the last read succeeded.
//! Test: `tests.rs`.

mod facts;
mod input;
mod replay;
pub(crate) mod rollup;
// #14782: the merge gate checks record shas with the selector's rule.
pub(crate) use self::input::is_full_sha;
mod select;
mod trial;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use self::input::Entry;
use self::select::Selection;
use super::queue_check::required_contexts;
use super::{EXIT_OK, GhRunner, repo_slug};
use crate::cli::PrQueueCheckArgs;

/// How long one `git` or `gh` call may take; a longer one is killed with its
/// helpers and stops the command (#14240).
pub(super) const CALL_LIMIT: Duration = Duration::from_secs(120);

/// Marks a member that was admitted on a WARN, in both text outputs.
const WARN_MARK: &str = " (WARN; the input file says no HIGH is open)";

/// What an output describes; only a `live` one may be built (#14240).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Live,
    Replay,
}

/// What a replay adds to the output.
#[derive(Debug, Serialize)]
struct Replay<'a> {
    warning: &'static str,
    assumed_count: usize,
    assumed: &'a [replay::Assumed],
}

/// The `--json` output; the text output renders the same value.
#[derive(Debug, Serialize)]
struct Report<'a> {
    mode: Mode,
    #[serde(skip_serializing_if = "Option::is_none")]
    replay: Option<Replay<'a>>,
    /// `owner/repo`; a replay reads no repository and names none.
    #[serde(skip_serializing_if = "Option::is_none")]
    repo: Option<&'a str>,
    base: &'a str,
    base_sha: &'a str,
    members: Vec<Member<'a>>,
    excluded: Vec<Excluded<'a>>,
}

#[derive(Debug, Serialize)]
struct Member<'a> {
    position: usize,
    number: u64,
    head: &'a str,
    /// The tree with this member merged onto the ones before it.
    tree: &'a str,
    /// Admitted on a WARN, because the input file says no HIGH is open.
    on_warn: bool,
}

#[derive(Debug, Serialize)]
struct Excluded<'a> {
    number: u64,
    head: &'a str,
    reason: &'static str,
    detail: &'a str,
}

impl<'a> Report<'a> {
    fn new(
        base: &'a str,
        base_sha: &'a str,
        entries: &'a BTreeMap<u64, Entry>,
        selection: &'a Selection,
        facts: &BTreeMap<u64, facts::Facts>,
    ) -> Self {
        let head = |n: &u64| entries.get(n).map_or("", |e| e.head.as_str());
        let members = selection.members.iter().enumerate();
        Self {
            mode: Mode::Live,
            replay: None,
            repo: None,
            base,
            base_sha,
            members: members
                .map(|(i, n)| Member {
                    position: i + 1,
                    number: *n,
                    head: head(n),
                    tree: &selection.trees[n],
                    on_warn: facts.get(n).is_some_and(facts::Facts::on_warn),
                })
                .collect(),
            excluded: selection
                .excluded
                .iter()
                .map(|(n, e)| Excluded {
                    number: *n,
                    head: head(n),
                    reason: e.reason.word(),
                    detail: &e.detail,
                })
                .collect(),
        }
    }

    fn text(&self) -> String {
        let mut out = match &self.replay {
            None => "mode live\n".to_string(),
            Some(r) => {
                let mut out = format!("mode replay\nwarning: {}\n", r.warning);
                out += &format!("assumed: {} fact(s)\n", r.assumed_count);
                for a in r.assumed {
                    let of = a.number.map(|n| format!("#{n} ")).unwrap_or_default();
                    out += &format!("{of}{}: {}\n", a.fact, a.why);
                }
                out
            }
        };
        out += &format!("base {} {}\n", self.base, self.base_sha);
        out += &format!("batch: {} PR(s)\n", self.members.len());
        for m in &self.members {
            out += &format!("{} #{} {} tree {}", m.position, m.number, m.head, m.tree);
            if m.on_warn {
                out += WARN_MARK;
            }
            out += "\n";
        }
        out += &format!("excluded: {} PR(s)\n", self.excluded.len());
        for e in &self.excluded {
            out += &format!("#{} {} {}: {}\n", e.number, e.head, e.reason, e.detail);
        }
        out
    }
}

/// The facts of one round: read from GitHub, or recorded (#14240).
#[derive(Debug)]
struct Round {
    /// `owner/repo` of a live run.
    repo: Option<String>,
    base_sha: String,
    required: Vec<String>,
    prs: BTreeMap<u64, facts::Facts>,
    /// The landing commit of each merge-after PR outside the batch file.
    landings: BTreeMap<u64, Option<String>>,
    /// `Some` on a replay: the facts that are on no record.
    assumed: Option<Vec<replay::Assumed>>,
}

/// Run `tm pr queue-check --batch`: print the selection, exit 0.
///
/// # Errors
///
/// Any failed or incomplete read; nothing is printed on stdout then.
///
/// Test: `run_*`.
pub(crate) fn run<R: GhRunner>(
    gh: &R,
    args: &PrQueueCheckArgs,
    file: &Path,
) -> anyhow::Result<i32> {
    let checkout = std::env::current_dir().context("cannot read the current directory")?;
    print!("{}", report(gh, args, file, &checkout)?);
    Ok(EXIT_OK)
}

/// Run `--batch` with `--replay <recorded>`: no GitHub access at all, which is
/// why this takes no [`GhRunner`].
///
/// # Errors
///
/// Any failed or incomplete read; nothing is printed on stdout then.
///
/// Test: `replay_*`.
pub(crate) fn run_replay(args: &PrQueueCheckArgs, recorded: &Path) -> anyhow::Result<i32> {
    let checkout = std::env::current_dir().context("cannot read the current directory")?;
    let file = args.batch.as_deref();
    let file = file.context("--replay needs the --batch file of the round")?;
    print!("{}", replay_report(args, file, recorded, &checkout)?);
    Ok(EXIT_OK)
}

fn read_entries(file: &Path) -> anyhow::Result<BTreeMap<u64, Entry>> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("cannot read the batch file {}", file.display()))?;
    input::parse(&text).with_context(|| format!("batch file {}", file.display()))
}

/// The merge-after PRs that are not in the batch file themselves.
fn outside_targets(entries: &BTreeMap<u64, Entry>) -> BTreeSet<u64> {
    let targets = entries.values().filter_map(|e| e.merge_after);
    targets.filter(|n| !entries.contains_key(n)).collect()
}

/// The whole output, or the first read that failed.
fn report<R: GhRunner>(
    gh: &R,
    args: &PrQueueCheckArgs,
    file: &Path,
    checkout: &Path,
) -> anyhow::Result<String> {
    let entries = read_entries(file)?;
    let slug = repo_slug(gh, args.repo.as_deref())?;
    let required = required_contexts(gh, &slug, &args.base)?;
    let base_sha = facts::base_tip(gh, &slug, &args.base)?;
    let mut prs = BTreeMap::new();
    for n in entries.keys() {
        let read = facts::read(gh, &slug, *n).with_context(|| format!("PR #{n}"))?;
        prs.insert(*n, read);
    }
    let mut landings = BTreeMap::new();
    for n in outside_targets(&entries) {
        let landing = facts::read_landing(gh, &slug, n);
        landings.insert(n, landing.with_context(|| format!("merge-after PR #{n}"))?);
    }
    let round = Round {
        repo: Some(slug),
        base_sha,
        required,
        prs,
        landings,
        assumed: None,
    };
    decide(args, &entries, round, checkout)
}

/// [`report`] over the facts in the file `recorded`.
fn replay_report(
    args: &PrQueueCheckArgs,
    file: &Path,
    recorded: &Path,
    checkout: &Path,
) -> anyhow::Result<String> {
    let entries = read_entries(file)?;
    let text = std::fs::read_to_string(recorded)
        .with_context(|| format!("cannot read the facts file {}", recorded.display()))?;
    let round = replay::parse(&text, &entries)
        .with_context(|| format!("facts file {}", recorded.display()))?;
    decide(args, &entries, round, checkout)
}

/// Judge, merge and select: one path for a live run and a replay.
fn decide(
    args: &PrQueueCheckArgs,
    entries: &BTreeMap<u64, Entry>,
    round: Round,
    checkout: &Path,
) -> anyhow::Result<String> {
    let base_sha = round.base_sha.as_str();
    let mut landings = round.landings;
    let mut prs = BTreeMap::new();
    let targets: BTreeSet<u64> = entries.values().filter_map(|e| e.merge_after).collect();
    for (n, read) in &round.prs {
        let judged = facts::judge(&entries[n], read, &round.required, &args.base);
        prs.insert(*n, judged.with_context(|| format!("PR #{n}"))?);
        if targets.contains(n) {
            landings.insert(*n, read.merge_commit.clone());
        }
    }

    // An excluded PR's head is not fetched: it takes no part in the merges.
    let live = prs.values().filter(|c| c.early.is_none());
    let mut shas: Vec<&str> = live.map(|c| c.head.as_str()).collect();
    shas.extend(landings.values().flatten().map(String::as_str));
    let scratch = match round.assumed {
        None => trial::Scratch::open(checkout, base_sha, &shas)?,
        Some(_) => trial::Scratch::open_offline(checkout, base_sha, &shas)?,
    };
    let mut landed = BTreeSet::new();
    for (n, sha) in &landings {
        if let Some(sha) = sha
            && scratch.is_on_base(sha)?
        {
            landed.insert(*n);
        }
    }
    let selection = select::select(&prs, &landed, base_sha, &scratch)?;
    scratch.close()?;

    let mut report = Report::new(&args.base, base_sha, entries, &selection, &round.prs);
    report.repo = round.repo.as_deref();
    if let Some(assumed) = &round.assumed {
        report.mode = Mode::Replay;
        report.replay = Some(Replay {
            warning: replay::WARNING,
            assumed_count: assumed.len(),
            assumed,
        });
    }
    Ok(if args.json {
        format!("{}\n", serde_json::to_string_pretty(&report)?)
    } else {
        report.text()
    })
}
