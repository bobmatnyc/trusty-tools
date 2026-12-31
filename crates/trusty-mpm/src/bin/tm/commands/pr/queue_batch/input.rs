//! The `tm pr queue-check --batch` input file (#14240).
//!
//! Why: the scanned sha, the merge order, pairs and the decisions the
//! integrator takes by hand are not on GitHub; this file is their one source.
//! What: JSON, because a truncated JSON document never parses. [`parse`]
//! refuses unknown and repeated keys, short shas, repeated PRs and references
//! that do not resolve. The format is documented in `--help`.
//! Test: `input_*` in `tests.rs`.

use std::collections::BTreeMap;

use anyhow::ensure;
use serde::Deserialize;

use super::select::Reason;

/// The whole input file.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    prs: Vec<Entry>,
}

/// One candidate PR.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub(super) number: u64,
    /// The full scanned head sha; every fact is bound to it.
    pub(super) head: String,
    /// The PR this one must merge after.
    #[serde(default)]
    pub(super) merge_after: Option<u64>,
    /// The PR that must land together with this one; both entries say so.
    #[serde(default)]
    pub(super) pair: Option<u64>,
    /// `true` states that no HIGH finding is open at `head`; it admits a WARN.
    #[serde(default)]
    pub(super) no_open_high: bool,
    /// An exclusion set by hand: one of [`Reason::BY_HAND`].
    #[serde(default)]
    pub(super) exclude: Option<Reason>,
}

/// Is `s` a full, lowercase hex sha?
///
/// #14782: the merge gate reads batch records with the same rule.
pub(crate) fn is_full_sha(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Parse and check the input file's text.
///
/// # Errors
///
/// Any input that is not complete and unambiguous.
///
/// Test: `input_refuses_every_malformed_file`, `input_accepts_the_help_example`.
pub(super) fn parse(text: &str) -> anyhow::Result<BTreeMap<u64, Entry>> {
    let input: Input = serde_json::from_str(text)?;
    ensure!(!input.prs.is_empty(), "`prs` lists no PR");
    let mut out = BTreeMap::new();
    for e in input.prs {
        let n = e.number;
        ensure!(n > 0, "PR number 0 is not a PR");
        ensure!(
            is_full_sha(&e.head),
            "#{n}: head `{}` is not a full 40-character lowercase sha",
            e.head
        );
        ensure!(
            e.merge_after != Some(n),
            "#{n} is set to merge after itself"
        );
        ensure!(e.merge_after != Some(0), "#{n}: PR number 0 is not a PR");
        if let Some(r) = e.exclude {
            ensure!(
                Reason::BY_HAND.contains(&r),
                "#{n}: `{}` is decided by the command, not by hand",
                r.word()
            );
        }
        ensure!(out.insert(n, e).is_none(), "#{n} is listed twice");
    }
    for (n, e) in &out {
        let Some(p) = e.pair else { continue };
        ensure!(p != *n, "#{n} is paired with itself");
        ensure!(
            out.get(&p).and_then(|o| o.pair) == Some(*n),
            "#{n} names #{p} as its pair, but no entry for #{p} names #{n}"
        );
    }
    Ok(out)
}
