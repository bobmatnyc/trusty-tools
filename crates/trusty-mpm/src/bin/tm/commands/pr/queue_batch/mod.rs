//! `tm pr queue-check --batch <file>`: which PRs enter a merge batch (#14240).
//!
//! Why: the batch list was made by hand from the same reads every time, and a
//! fact read at another commit than the scanned one is easy to miss.
//! What: [`run`] reads the input file, then GitHub, then does trial merges in
//! a scratch repository, and prints the members in order and one reason per
//! excluded PR. It writes nothing to GitHub or to the checkout. It fails
//! closed: every read error propagates, and the list is printed only after the
//! last read succeeded.
//! Test: `tests.rs`.

mod facts;
mod input;
mod select;
mod trial;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use serde::Serialize;

use self::input::Entry;
use self::select::Selection;
use super::queue_check::required_contexts;
use super::{EXIT_OK, GhRunner, repo_slug};
use crate::cli::PrQueueCheckArgs;

/// How long one `git` or `gh` call may take; a longer one is killed with its
/// helpers and stops the command (#14240).
pub(super) const CALL_LIMIT: Duration = Duration::from_secs(120);

/// The `--json` output; the text output renders the same value.
#[derive(Debug, Serialize)]
struct Report<'a> {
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
    ) -> Self {
        let head = |n: &u64| entries.get(n).map_or("", |e| e.head.as_str());
        let members = selection.members.iter().enumerate();
        Self {
            base,
            base_sha,
            members: members
                .map(|(i, n)| Member {
                    position: i + 1,
                    number: *n,
                    head: head(n),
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
        let mut out = format!("base {} {}\n", self.base, self.base_sha);
        out += &format!("batch: {} PR(s)\n", self.members.len());
        for m in &self.members {
            out += &format!("{} #{} {}\n", m.position, m.number, m.head);
        }
        out += &format!("excluded: {} PR(s)\n", self.excluded.len());
        for e in &self.excluded {
            out += &format!("#{} {} {}: {}\n", e.number, e.head, e.reason, e.detail);
        }
        out
    }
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

/// The whole output, or the first read that failed.
fn report<R: GhRunner>(
    gh: &R,
    args: &PrQueueCheckArgs,
    file: &Path,
    checkout: &Path,
) -> anyhow::Result<String> {
    let text = std::fs::read_to_string(file)
        .with_context(|| format!("cannot read the batch file {}", file.display()))?;
    let entries = input::parse(&text).with_context(|| format!("batch file {}", file.display()))?;

    let slug = repo_slug(gh, args.repo.as_deref())?;
    let required = required_contexts(gh, &slug, &args.base)?;
    let base_sha = facts::base_tip(gh, &slug, &args.base)?;
    let mut prs = BTreeMap::new();
    let mut landings = BTreeMap::new();
    for (n, entry) in &entries {
        let read = facts::read(gh, &slug, *n).with_context(|| format!("PR #{n}"))?;
        let judged = facts::judge(entry, &read, &required, &args.base);
        prs.insert(*n, judged.with_context(|| format!("PR #{n}"))?);
        landings.insert(*n, read.merge_commit);
    }
    let targets: BTreeSet<u64> = entries.values().filter_map(|e| e.merge_after).collect();
    landings.retain(|n, _| targets.contains(n));
    for n in &targets {
        if !entries.contains_key(n) {
            let landing = facts::read_landing(gh, &slug, *n);
            landings.insert(*n, landing.with_context(|| format!("merge-after PR #{n}"))?);
        }
    }

    // An excluded PR's head is not fetched: it takes no part in the merges.
    let live = prs.values().filter(|c| c.early.is_none());
    let mut shas: Vec<&str> = live.map(|c| c.head.as_str()).collect();
    shas.extend(landings.values().flatten().map(String::as_str));
    let scratch = trial::Scratch::open(checkout, &base_sha, &shas)?;
    let mut landed = BTreeSet::new();
    for (n, sha) in &landings {
        if let Some(sha) = sha
            && scratch.is_on_base(sha)?
        {
            landed.insert(*n);
        }
    }
    let selection = select::select(&prs, &landed, &base_sha, &scratch)?;
    scratch.close()?;

    let report = Report::new(&args.base, &base_sha, &entries, &selection);
    Ok(if args.json {
        format!("{}\n", serde_json::to_string_pretty(&report)?)
    } else {
        report.text()
    })
}
