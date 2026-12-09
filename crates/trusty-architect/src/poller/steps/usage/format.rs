//! The `usage.py summary` and `usage.py plan` text: `format_summary`,
//! `format_plan`, `format_runway` and `_hm` at the P3 freeze (Architect
//! 2088d57a4b).
//!
//! Why: the owner and the Architect read cutover plans and per-account usage
//! as this text, so the port must print what the prototype prints, byte for
//! byte (#12030 P3c1).
//! What: pure renderers over [`Plan`], [`Runway`] and ledger rows. Times are
//! relative to `now` ([`super::display`]); a reading's own `ts` and the plan
//! header keep ISO text. Where the prototype raises (a malformed row, or a
//! plan whose fields disagree), these return an error and never a default.
//! Known divergence: `models {…}` lists a reading's `weekly_models` keys in
//! sorted order, where the prototype keeps the ledger line's order
//! (`serde_json` without `preserve_order`; README, `weekly_models_keys_sorted`).
//! Test: `format_matches_python_goldens` (`tests/parity_usage_format.rs`),
//! `test_summary_says_reset_passed_for_a_past_reset` (`tests/usage_ported.rs`).

use super::display::{dur, in_text, reset_text};
use super::ledger::{Pct, Reading, latest_by_account, truthy};
use super::plan::{Effective, Plan, Runway, Window, effective, project};
use super::utc::UtcTime;
use crate::error::UsageError;
use crate::poller::pyfmt::py_g;
use crate::spec_drift::py::py_str;

const NO_RATE: &str = "no weekly burn rate yet (needs two readings 10+ min apart in one window)";

/// The error Python's `TypeError` maps to when a field the text needs is
/// `None`.
fn missing(key: &str, want: &'static str) -> UsageError {
    UsageError::WrongType {
        key: key.to_owned(),
        value: "null".to_owned(),
        want,
    }
}

/// `_hm(delta_s)`: hours with one decimal, a negative span counting as zero.
pub fn hm(delta_s: f64) -> String {
    let h = if delta_s > 0.0 { delta_s } else { 0.0 } / 3600.0;
    format!("{h:.1} h")
}

/// `f"{v:g}"` of a weekly percent the text requires.
fn pct_g(v: Option<Pct>) -> Result<String, UsageError> {
    v.map(|p| py_g(p.get()))
        .ok_or_else(|| missing("pctwk", "a number"))
}

/// `format_runway(rw)`: capacity, runway, the first reset and the accounts
/// with no weekly reading.
///
/// # Errors
/// [`UsageError::WrongType`] when a rate is set without `runway_h`, or a
/// first reset without `gap_h` (Python raises `TypeError` there).
pub fn format_runway(rw: &Runway) -> Result<Vec<String>, UsageError> {
    let mut lines = vec![format!(
        "Weekly capacity left across accounts: {} points (100 = one account's week)",
        py_g(rw.left)
    )];
    match rw.rate.filter(|r| *r != 0.0) {
        Some(rate) => {
            let h = rw.runway_h.ok_or_else(|| missing("runway_h", "a number"))?;
            let on = rw.rate_account.as_deref().unwrap_or("None");
            lines.push(format!(
                "Runway at the measured weekly burn ({rate:.1} points/h, measured on {on}): {h:.1} h"
            ));
        }
        None => lines.push(format!("Runway: {NO_RATE}")),
    }
    if let Some((_, acct)) = &rw.first_reset {
        let gap = rw.gap_h.ok_or_else(|| missing("gap_h", "a number"))?;
        lines.push(format!(
            "First weekly reset: {acct} in {}",
            dur(gap * 3600.0)
        ));
        if let Some(covers) = rw.covers_gap {
            let verb = if covers { "covers" } else { "does NOT cover" };
            lines.push(format!("Runway {verb} the gap to that reset"));
        }
    }
    if !rw.missing.is_empty() {
        lines.push(format!("No weekly reading: {}", rw.missing.join(", ")));
    }
    Ok(lines)
}

/// The `Next account:` block of a plan that needs a cutover.
fn next_lines(
    acct: &str,
    e: &Effective,
    now: UtcTime,
    out: &mut Vec<String>,
) -> Result<(), UsageError> {
    out.push(format!("Next account: {acct}"));
    let inferred = if e.inferredwk {
        " (inferred: reset passed)"
    } else {
        ""
    };
    out.push(format!(
        "  - weekly {}% used, resets {}{inferred}",
        pct_g(e.pctwk)?,
        in_text(e.resetwk, now, false)
    ));
    let stale = if e.stale { " (STALE)" } else { "" };
    out.push(format!(
        "  - reading {} old, source {}{stale}",
        hm(e.age),
        py_str(&e.source)
    ));
    Ok(())
}

/// `format_plan(p)`: the header, the note, the cutover verdict with its
/// triggers, next account, alternatives and ineligible accounts, then the
/// runway.
///
/// # Errors
/// [`UsageError::WrongType`] where the prototype raises `TypeError`: a plan
/// that needs a cutover with no `switch_at`, a ranked account with no weekly
/// percent, or as [`format_runway`].
pub fn format_plan(p: &Plan) -> Result<String, UsageError> {
    let now = p.now;
    let current = p.current.as_deref().unwrap_or("None");
    let mut out = vec![format!(
        "Cutover plan at {} (current account: {current})",
        now.iso()
    )];
    out.extend(p.note.iter().filter(|n| !n.is_empty()).cloned());
    if !p.need {
        out.push(
            "No cutover needed: no limit is reached or projected before its reset.".to_owned(),
        );
    } else {
        let at = p.switch_at.ok_or_else(|| missing("switch_at", "a time"))?;
        let when = if at <= now {
            "now".to_owned()
        } else {
            format!("within {}", dur(at.seconds_since(now)))
        };
        out.push(format!("CUTOVER RECOMMENDED. Cut over {when}"));
        out.extend(p.triggers.iter().map(|(_, r)| format!("  - {r}")));
        match &p.next {
            Some((acct, e)) => {
                next_lines(acct, e, now, &mut out)?;
                for (acct2, e2) in &p.alternatives {
                    out.push(format!(
                        "Alternative: {acct2} (weekly {}%, resets {})",
                        pct_g(e2.pctwk)?,
                        in_text(e2.resetwk, now, false)
                    ));
                }
            }
            None => out.push("Next account: none eligible".to_owned()),
        }
        for (acct, why) in &p.skipped {
            out.push(format!("Not eligible: {acct} ({why})"));
        }
    }
    if let Some(rw) = &p.runway {
        out.extend(format_runway(rw)?);
    }
    Ok(out.join("\n"))
}

/// `pct(v, inf)` inside `format_summary`: `?` for no figure, else `v:g` and
/// `%`, with `*` when inferred.
fn summary_pct(v: Option<Pct>, inferred: bool) -> String {
    match v {
        None => "?".to_owned(),
        Some(p) => format!("{}%{}", py_g(p.get()), if inferred { "*" } else { "" }),
    }
}

/// `format_summary(rows, now, current)`: one block per account (the current
/// account first, then by name), the inferred-figure footnote, and the
/// current account's weekly burn. `current` defaults to the newest row's
/// account.
///
/// # Errors
/// As [`effective`] and [`project`]: a row whose time or weekly percent is
/// malformed fails the whole text, as in the prototype.
pub fn format_summary(
    rows: &[Reading],
    now: UtcTime,
    current: Option<&str>,
) -> Result<String, UsageError> {
    let mut last = latest_by_account(rows);
    let current = current
        .filter(|c| !c.is_empty())
        .or_else(|| rows.last().map(|r| r.account.as_str()));
    let mut out = vec![
        format!(
            "Usage at {}; current account: {}",
            now.iso(),
            current.unwrap_or("None")
        ),
        String::new(),
    ];
    last.sort_by(|a, b| (Some(a.0) != current, a.0).cmp(&(Some(b.0) != current, b.0)));
    for (acct, rec) in &last {
        let e = effective(rec, now)?;
        let mark = if Some(*acct) == current { '>' } else { ' ' };
        out.push(format!("{mark} {acct}"));
        let models = match rec.get("weekly_models") {
            v if truthy(v) => format!("  models {}", py_str(v)),
            _ => String::new(),
        };
        out.push(format!(
            "    wk  {:>6}  {}{models}",
            summary_pct(e.pctwk, e.inferredwk),
            reset_text(rec.reset("resetwk")?, now)
        ));
        let flags = if e.stale { " STALE" } else { "" };
        out.push(format!(
            "    read {}  age {}  source {}{flags}",
            rec.ts,
            hm(e.age),
            py_str(rec.get("source"))
        ));
    }
    out.push(String::new());
    out.push(
        "* inferred: the reading's reset time has passed, so the window counts as 0%.".to_owned(),
    );
    if let Some(cur) = current.filter(|c| last.iter().any(|(a, _)| a == c)) {
        out.push(match project(rows, cur, now, Window::Week)? {
            None => "Burn weekly: no rate yet (needs two readings 10+ min apart in one window)"
                .to_owned(),
            Some(pr) => {
                let after = if pr.before_reset {
                    ""
                } else {
                    " (after reset: not reached)"
                };
                format!(
                    "Burn weekly: {:.1} %/h; projected 100% {}{after}",
                    pr.rate,
                    in_text(Some(pr.at), now, true)
                )
            }
        });
    }
    Ok(out.join("\n"))
}
