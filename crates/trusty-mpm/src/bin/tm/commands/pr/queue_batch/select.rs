//! The batch selection itself (#14240): pure over the facts and a [`Repo`].
//!
//! Why: which PRs enter a batch, and in which order, must follow from the
//! facts alone, so a test can pin every rule with no network.
//! What: [`select`] places one unit at a time, a unit being a single PR or a
//! pair. A pair is judged as a whole and its two members stand next to each
//! other, so an admitted member never leaves again and no PR is ever judged
//! against one that is not in the final batch.
//! Test: `order_*`, `pair_*`, `cycle_*`, `reason_*` in `tests.rs`.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::input::Entry;

/// The most PRs one batch holds.
pub(super) const CAP: usize = 8;

/// The scripts that choose or run the tests of a batch, under `scripts/`: the
/// `SELECTOR_FILES` and `GATE_FILES` lists of `scripts/lib/gate_plan.py`. A PR
/// that changes one goes last.
/// Test: `gate_scripts_match_gate_plan`.
pub(super) const GATE_SCRIPTS: [&str; 8] = [
    "select-test-crates.sh",
    "ci-crate-relevance.sh",
    "detect-docs-only.sh",
    "lib/source_class.sh",
    "test_gate.py",
    "lib/gate_common.py",
    "lib/gate_plan.py",
    "lib/gate_verify.py",
];

/// Why a PR is out, in table order: when several hold, the first wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) enum Reason {
    #[serde(rename = "not pushed")]
    NotPushed,
    #[serde(rename = "hold label")]
    HoldLabel,
    #[serde(rename = "changes requested")]
    ChangesRequested,
    #[serde(rename = "critic block")]
    CriticBlock,
    #[serde(rename = "no verdict")]
    NoVerdict,
    #[serde(rename = "no scan")]
    NoScan,
    #[serde(rename = "no rung")]
    NoRung,
    #[serde(rename = "no D03")]
    NoD03,
    #[serde(rename = "red")]
    Red,
    #[serde(rename = "pending")]
    Pending,
    #[serde(rename = "missing")]
    Missing,
    #[serde(rename = "Merge-after not met")]
    MergeAfter,
    #[serde(rename = "owed check too late")]
    OwedCheck,
    #[serde(rename = "text conflict")]
    TextConflict,
    #[serde(rename = "local check failed")]
    LocalCheck,
    #[serde(rename = "size cap")]
    SizeCap,
    #[serde(rename = "removed after failure")]
    Removed,
}

impl Reason {
    /// The reasons the integrator may set in the input file.
    pub(super) const BY_HAND: [Reason; 7] = [
        Reason::CriticBlock,
        Reason::NoScan,
        Reason::NoD03,
        Reason::OwedCheck,
        Reason::TextConflict,
        Reason::LocalCheck,
        Reason::Removed,
    ];

    /// The fixed word of the exclusion table; `--json` renders the same one.
    pub(super) fn word(self) -> &'static str {
        match self {
            Reason::NotPushed => "not pushed",
            Reason::HoldLabel => "hold label",
            Reason::ChangesRequested => "changes requested",
            Reason::CriticBlock => "critic block",
            Reason::NoVerdict => "no verdict",
            Reason::NoScan => "no scan",
            Reason::NoRung => "no rung",
            Reason::NoD03 => "no D03",
            Reason::Red => "red",
            Reason::Pending => "pending",
            Reason::Missing => "missing",
            Reason::MergeAfter => "Merge-after not met",
            Reason::OwedCheck => "owed check too late",
            Reason::TextConflict => "text conflict",
            Reason::LocalCheck => "local check failed",
            Reason::SizeCap => "size cap",
            Reason::Removed => "removed after failure",
        }
    }
}

/// One exclusion: the fixed reason and what it rests on, on one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Exclusion {
    pub(super) reason: Reason,
    pub(super) detail: String,
}

impl Exclusion {
    pub(super) fn new(reason: Reason, detail: &str) -> Self {
        // A check or label name may hold a line break; the output is one line.
        let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        Self { reason, detail }
    }
}

/// One PR as the selection sees it.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub(super) number: u64,
    pub(super) head: String,
    after: Option<u64>,
    pair: Option<u64>,
    /// The first reason above the merge-after row.
    pub(super) early: Option<Exclusion>,
    /// The first reason below it, which can only be one set by hand.
    late: Option<Exclusion>,
}

impl Candidate {
    pub(super) fn new(entry: &Entry, found: Vec<Exclusion>) -> Self {
        let (early, late): (Vec<_>, Vec<_>) = found
            .into_iter()
            .partition(|e| e.reason < Reason::MergeAfter);
        Self {
            number: entry.number,
            head: entry.head.clone(),
            after: entry.merge_after,
            pair: entry.pair,
            early: early.into_iter().min_by_key(|e| e.reason),
            late: late.into_iter().min_by_key(|e| e.reason),
        }
    }
}

/// The answer of one trial merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Merged {
    /// Text-clean; the commit that holds the result, and its tree.
    Clean { commit: String, tree: String },
    /// The paths that conflict.
    Conflict(Vec<String>),
}

/// The git reads the selection needs; an `Err` stops the command.
pub(super) trait Repo {
    /// The paths `head` changes against its merge base with the base tip.
    fn changed_paths(&self, head: &str) -> anyhow::Result<Vec<String>>;
    /// Merge `head` onto `onto` without touching the repository.
    fn trial(&self, onto: &str, head: &str) -> anyhow::Result<Merged>;
}

/// Who is in, in order, and why every other PR is out.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) members: Vec<u64>,
    /// #14240: the tree once a member is merged onto the ones before it.
    pub(super) trees: BTreeMap<u64, String>,
    pub(super) excluded: BTreeMap<u64, Exclusion>,
}

/// The selection while units are being placed.
struct Run<'a> {
    prs: &'a BTreeMap<u64, Candidate>,
    /// Merge-after PRs that are on the base branch.
    landed: &'a BTreeSet<u64>,
    /// The PRs that change a gate script.
    gate: BTreeSet<u64>,
    tip: String,
    done: Selection,
}

/// Choose the members and their order.
///
/// What: of the units whose merge-after PRs are settled, the next is the one
/// that changes no gate script, then the lowest number; a pair stands at its
/// lower number. Units that wait for each other are excluded together, so the
/// loop ends after at most one pass per unit.
///
/// # Errors
///
/// Any [`Repo`] failure.
///
/// Test: `order_*`, `cycle_*`, `size_cap_*`.
pub(super) fn select(
    prs: &BTreeMap<u64, Candidate>,
    landed: &BTreeSet<u64>,
    base_tip: &str,
    repo: &dyn Repo,
) -> anyhow::Result<Selection> {
    let mut gate = BTreeSet::new();
    for c in prs.values().filter(|c| c.early.is_none()) {
        let is_gate = |p: &String| {
            p.strip_prefix("scripts/")
                .is_some_and(|s| GATE_SCRIPTS.contains(&s))
        };
        if repo.changed_paths(&c.head)?.iter().any(is_gate) {
            gate.insert(c.number);
        }
    }
    let mut run = Run {
        prs,
        landed,
        gate,
        tip: base_tip.to_string(),
        done: Selection::default(),
    };
    let mut waiting: Vec<Vec<&Candidate>> = prs
        .values()
        .filter(|c| c.pair.is_none_or(|p| c.number < p))
        .map(|c| {
            let partner = c.pair.and_then(|p| prs.get(&p));
            std::iter::once(c).chain(partner).collect()
        })
        .collect();
    while !waiting.is_empty() {
        let next = waiting
            .iter()
            .enumerate()
            .filter(|(_, u)| run.is_ready(u))
            .min_by_key(|(_, u)| (run.is_gate(u), u[0].number))
            .map(|(i, _)| i);
        let Some(i) = next else {
            run.exclude_blocked(&waiting);
            break;
        };
        let unit = waiting.remove(i);
        run.place(unit, repo)?;
    }
    Ok(run.done)
}

impl Run<'_> {
    fn is_gate(&self, unit: &[&Candidate]) -> bool {
        unit.iter().any(|c| self.gate.contains(&c.number))
    }

    /// The merge-after PRs outside `unit` that are not settled yet.
    fn waits_for(&self, unit: &[&Candidate]) -> Vec<u64> {
        unit.iter()
            .filter_map(|c| c.after)
            .filter(|d| {
                !self.landed.contains(d)
                    && !self.done.members.contains(d)
                    && !self.done.excluded.contains_key(d)
                    && self.prs.contains_key(d)
                    && !unit.iter().any(|c| c.number == *d)
            })
            .collect()
    }

    /// A unit with an exclusion of its own waits for nothing: it is out.
    fn is_ready(&self, unit: &[&Candidate]) -> bool {
        unit.iter().any(|c| c.early.is_some()) || self.waits_for(unit).is_empty()
    }

    /// Admit `unit` as a whole, or exclude each member with one reason.
    ///
    /// Test: `pair_*`, `the_first_reason_in_the_table_wins`.
    fn place(&mut self, mut unit: Vec<&Candidate>, repo: &dyn Repo) -> anyhow::Result<()> {
        // Inside a pair: merge-after first, then gate scripts last, then number.
        unit.sort_by_key(|c| (self.gate.contains(&c.number), c.number));
        if let [a, b] = unit[..]
            && a.after == Some(b.number)
        {
            unit.swap(0, 1);
        }
        let any_early = unit.iter().any(|c| c.early.is_some());
        let full = self.done.members.len() + unit.len() > CAP;
        let mut tip = self.tip.clone();
        let mut trees = Vec::new();
        let mut own: Vec<Option<Exclusion>> = Vec::new();
        for (i, c) in unit.iter().enumerate() {
            let late = |last: Reason| c.late.clone().filter(|e| e.reason <= last);
            let mut out = c
                .early
                .clone()
                .or_else(|| self.unmet(c, &unit[..i]))
                .or_else(|| late(Reason::TextConflict));
            // A partner that is out already decides this unit; nothing to merge.
            if out.is_none() && !any_early {
                match repo.trial(&tip, &c.head)? {
                    Merged::Clean { commit, tree } => {
                        tip = commit;
                        trees.push((c.number, tree));
                    }
                    Merged::Conflict(paths) => {
                        let detail = format!("conflicts in {}", paths.join(", "));
                        out = Some(Exclusion::new(Reason::TextConflict, &detail));
                    }
                }
                let cap = || {
                    let detail = format!("the batch holds {CAP} PRs at most");
                    full.then(|| Exclusion::new(Reason::SizeCap, &detail))
                };
                out = out.or_else(|| late(Reason::LocalCheck)).or_else(cap);
            }
            own.push(out.or_else(|| late(Reason::Removed)));
        }
        if own.iter().all(Option::is_none) {
            self.done.members.extend(unit.iter().map(|c| c.number));
            self.done.trees.extend(trees);
            self.tip = tip;
            return Ok(());
        }
        // The member with the earlier reason keeps it; the other one is out
        // because its partner is, unless a reason above that row holds for it.
        let ranks: Vec<_> = own.iter().map(|o| o.as_ref().map(|e| e.reason)).collect();
        for (i, (c, mine)) in unit.iter().zip(own).enumerate() {
            let partner = ranks.iter().enumerate().find(|(j, _)| *j != i);
            let partner = partner.and_then(|(_, r)| *r);
            let by_partner = || {
                let detail = format!("its pair #{} is out", c.pair.unwrap_or_default());
                Exclusion::new(Reason::MergeAfter, &detail)
            };
            let exclusion = match mine {
                Some(e) if e.reason <= Reason::MergeAfter => e,
                Some(e) if partner.is_none_or(|p| e.reason <= p) => e,
                _ => by_partner(),
            };
            self.done.excluded.insert(c.number, exclusion);
        }
        Ok(())
    }

    /// The merge-after exclusion of `c`, whose unit members in `before` go first.
    fn unmet(&self, c: &Candidate, before: &[&Candidate]) -> Option<Exclusion> {
        let d = c.after?;
        let met = self.landed.contains(&d)
            || self.done.members.contains(&d)
            || before.iter().any(|b| b.number == d);
        (!met).then(|| {
            let detail = format!("#{d} is not on the base branch or earlier in the batch");
            Exclusion::new(Reason::MergeAfter, &detail)
        })
    }

    /// Exclude every unit left when none is ready: merge-after cycles, and the
    /// units that wait for one.
    ///
    /// Test: `cycle_is_excluded_and_named`, `cycle_through_a_pair_is_excluded`.
    fn exclude_blocked(&mut self, waiting: &[Vec<&Candidate>]) {
        let unit_of = |n: u64| waiting.iter().position(|u| u.iter().any(|c| c.number == n));
        // #14240: read before the first exclusion below; an excluded PR no
        // longer counts as waited for, and the detail would name nothing.
        let waits: Vec<Vec<u64>> = waiting.iter().map(|u| self.waits_for(u)).collect();
        let edges: Vec<Vec<usize>> = waits
            .iter()
            .map(|w| w.iter().copied().filter_map(unit_of).collect())
            .collect();
        let reach = |from: usize| {
            let mut seen = BTreeSet::new();
            let mut todo = edges[from].clone();
            while let Some(i) = todo.pop() {
                if seen.insert(i) {
                    todo.extend(&edges[i]);
                }
            }
            seen
        };
        let reaches: Vec<BTreeSet<usize>> = (0..waiting.len()).map(reach).collect();
        for (i, unit) in waiting.iter().enumerate() {
            let ring: BTreeSet<u64> = reaches[i]
                .iter()
                .filter(|j| reaches[**j].contains(&i))
                .flat_map(|j| waiting[*j].iter().map(|c| c.number))
                .collect();
            let detail = if ring.is_empty() {
                let on: Vec<String> = waits[i].iter().map(|n| format!("#{n}")).collect();
                format!("waits for {}, which is not in the batch", on.join(", "))
            } else {
                let named: Vec<String> = ring.iter().map(|n| format!("#{n}")).collect();
                format!("merge-after cycle: {}", named.join(", "))
            };
            for c in unit {
                self.done
                    .excluded
                    .insert(c.number, Exclusion::new(Reason::MergeAfter, &detail));
            }
        }
    }
}
