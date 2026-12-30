//! `tm pr merge`'s staleness check (#14782).
//!
//! Why: owner ruling 2026-12-30 — a merge whose evidence is stale is refused:
//! the base or a member head moved after the test. The check must run on
//! GitHub's state as it is when the merge is called, not when it was grouped.
//! What: [`refusal`] reads the base tip and its commit time in one GraphQL
//! call, and decides by ancestry with GitHub's compare API, never by time: a
//! re-run of a check reuses its first event's merge ref, so a later start
//! time proves nothing about the base it tested (critic H4).
//! With a batch record: the PR head is `combined_head`; the base is still
//! `base_sha`, and `grouped_at` is not before that commit (critic H1);
//! `base_sha` and every member head are ancestors of `combined_head` (critic
//! H2); each member PR is still open at its recorded head, or behind it with
//! no force-push after `grouped_at` (a member not yet pushed; a rewind is a
//! force-push, critic M1). With no record: the head contains the base tip, so
//! any check on the head tested that base, with or without checks (critic
//! M3). It runs for every merge (#14782 open question 5, default ruling). A
//! failed read is an `Err`; nothing merges.
//! Residual: GitHub's merge call can pin the head (`--match-head-commit`) but
//! not the base, so a base push between this read and that call is not seen.
//! Test: `merge_batch_tests.rs` (`pr_14782_a_moved_*`, `pr_14782_an_unpushed_*`,
//! `pr_14782_a_rerun_on_an_old_base_refuses`, `pr_14782_a_rewound_member_refuses`).

use serde::Deserialize;

use super::batch_record::{BatchRecord, stamp};
use super::merge::MergeView;
use super::{GhRunner, argv};

/// The base tip and its commit time.
const BASE_TIP: &str = "query($owner:String!,$name:String!,$ref:String!){repository(owner:$owner,\
name:$name){ref(qualifiedName:$ref){target{oid ... on Commit{committedDate}}}}}";

/// The base tip, as [`BASE_TIP`] answers it through `--jq`.
#[derive(Debug, Deserialize)]
struct Tip {
    oid: String,
    #[serde(default, rename = "committedDate")]
    committed: String,
}

/// One member PR's state and head.
#[derive(Debug, Deserialize)]
struct MemberLive {
    #[serde(default)]
    state: String,
    #[serde(default, rename = "headRefOid")]
    head: String,
}

/// The refusal for stale evidence, or `None` when nothing moved.
///
/// What: see the module doc. Every reason starts `stale-evidence:`, but for
/// a `grouped_at` before the base commit (`batch-record-incomplete:`).
/// Test: `pr_14782_a_moved_base_refuses`, `pr_14782_a_moved_member_head_refuses`,
/// `pr_14782_an_unpushed_member_behind_the_record_merges`,
/// `pr_14782_a_single_whose_base_moved_after_its_checks_refuses`,
/// `pr_14782_a_rerun_on_an_old_base_refuses`,
/// `pr_14782_a_grouped_at_outside_its_bounds_refuses`,
/// `pr_14782_a_combined_head_missing_a_member_or_the_base_refuses`,
/// `pr_14782_a_rewound_member_refuses`.
pub(crate) fn refusal<R: GhRunner>(
    gh: &R,
    slug: &str,
    view: &MergeView,
    record: Option<&BatchRecord>,
) -> anyhow::Result<Option<String>> {
    let base = view.base_ref_name.trim();
    let tip = base_tip(gh, slug, base)?;
    let head = view.head_ref_oid.trim();
    let Some(record) = record else {
        // #14782 critic H4, M3: ancestry, so a re-run on the old base is stale.
        return Ok(match compare(gh, slug, &tip.oid, head)?.as_str() {
            "ahead" | "identical" => None,
            _ => Some(format!(
                "stale-evidence: the head {head} does not contain the tip {} of the base \
                 `{base}`, so no check on it tested that base; update the branch (`gh pr \
                 update-branch {}`) and let its checks run on the new head (#14782)",
                tip.oid, view.number
            )),
        });
    };
    if head != record.combined_head {
        return Ok(Some(format!(
            "stale-evidence: the PR head moved {} -> {head} after the batch was tested (#14782)",
            record.combined_head
        )));
    }
    if tip.oid != record.base_sha {
        return Ok(Some(format!(
            "stale-evidence: the base `{base}` moved {} -> {} after the batch was tested; \
             build and test the batch again (#14782)",
            record.base_sha, tip.oid
        )));
    }
    // #14782 critic H1: a batch is grouped on its base, so not before it.
    match (stamp(&tip.committed), record.grouped()) {
        (Some(landed), Some(grouped)) if grouped >= landed => {}
        (Some(landed), _) => {
            return Ok(Some(format!(
                "batch-record-incomplete: grouped_at {} is before the base commit {} at {}, \
                 so it cannot name the peers open when the batch was grouped (#14782)",
                record.grouped_at.trim(),
                tip.oid,
                landed.to_rfc3339()
            )));
        }
        (None, _) => {
            return Ok(Some(format!(
                "stale-evidence: GitHub gave no commit time for `{base}` at {} (#14782)",
                tip.oid
            )));
        }
    }
    // #14782 critic H2: the combined head is built on the base from every member.
    if compare(gh, slug, &record.base_sha, head)? != "ahead" {
        return Ok(Some(format!(
            "stale-evidence: the combined head {head} is not built on base_sha {} (#14782)",
            record.base_sha
        )));
    }
    for m in &record.members {
        if !matches!(
            compare(gh, slug, &m.head, head)?.as_str(),
            "ahead" | "identical"
        ) {
            return Ok(Some(format!(
                "stale-evidence: member #{} at {} is not in the combined head {head}, so the \
                 batch was not built from it (#14782)",
                m.number, m.head
            )));
        }
    }
    for m in record.members.iter().filter(|m| m.number != view.number) {
        if let Some(reason) = member_refusal(gh, slug, m.number, &m.head, record)? {
            return Ok(Some(reason));
        }
    }
    Ok(None)
}

/// GitHub's compare status of `head` against `base`: `ahead` when `base` is
/// an ancestor of `head`, else `identical`, `behind` or `diverged`.
fn compare<R: GhRunner>(gh: &R, slug: &str, base: &str, head: &str) -> anyhow::Result<String> {
    let path = format!("repos/{slug}/compare/{base}...{head}");
    let c = argv(&["api", &path, "--jq", ".status"]);
    Ok(gh.run(&c)?.stdout_ok(&c)?.trim().to_string())
}

/// The refusal for member `n` recorded at `head`, or `None` when it holds.
fn member_refusal<R: GhRunner>(
    gh: &R,
    slug: &str,
    n: u64,
    head: &str,
    record: &BatchRecord,
) -> anyhow::Result<Option<String>> {
    let num = n.to_string();
    let a = argv(&[
        "pr",
        "view",
        &num,
        "--repo",
        slug,
        "--json",
        "state,headRefOid",
    ]);
    let live: MemberLive = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
        .map_err(|e| anyhow::anyhow!("cannot parse the state of member #{n}: {e}"))?;
    if !live.state.eq_ignore_ascii_case("OPEN") {
        return Ok(Some(format!(
            "stale-evidence: member #{n} is {} (#14782)",
            live.state.trim().to_uppercase()
        )));
    }
    if live.head == head {
        return Ok(None);
    }
    // #14782 (open question 2, default ruling): a member grouped before its
    // push sits ahead of its PR head; anything else moved.
    let moved = format!(
        "stale-evidence: member #{n} moved {head} -> {} after the batch was tested (#14782)",
        live.head
    );
    if compare(gh, slug, &live.head, head)? != "ahead" {
        return Ok(Some(moved));
    }
    // #14782 critic M1: a rewind (a force-push back) also reads `ahead`.
    let path = format!("repos/{slug}/issues/{n}/timeline");
    let jq = ".[] | select(.event == \"head_ref_force_pushed\") | .created_at";
    let t = argv(&["api", "--paginate", &path, "--jq", jq]);
    let pushes = gh.run(&t)?.stdout_ok(&t)?;
    let grouped = record.grouped();
    for line in pushes.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let at = stamp(line).ok_or_else(|| {
            anyhow::anyhow!("member #{n}: a force-push time `{line}` will not parse")
        })?;
        if grouped.is_none_or(|g| at >= g) {
            return Ok(Some(format!(
                "stale-evidence: member #{n} was force-pushed at {line}, after the batch was \
                 grouped, to {} (#14782)",
                live.head
            )));
        }
    }
    Ok(None)
}

/// The tip of `base` and its commit time.
fn base_tip<R: GhRunner>(gh: &R, slug: &str, base: &str) -> anyhow::Result<Tip> {
    let (owner, name) = slug
        .split_once('/')
        .ok_or_else(|| anyhow::anyhow!("`{slug}` is not owner/repo"))?;
    let query = format!("query={BASE_TIP}");
    let owner = format!("owner={owner}");
    let name = format!("name={name}");
    let qualified = format!("ref=refs/heads/{base}");
    let a = argv(&[
        "api",
        "graphql",
        "-f",
        &query,
        "-f",
        &owner,
        "-f",
        &name,
        "-f",
        &qualified,
        "--jq",
        ".data.repository.ref.target",
    ]);
    let tip: Tip = serde_json::from_str(&gh.run(&a)?.stdout_ok(&a)?)
        .map_err(|e| anyhow::anyhow!("cannot read the tip of `{base}`: {e}"))?;
    anyhow::ensure!(
        super::queue_batch::is_full_sha(&tip.oid),
        "GitHub gave no full sha for `{base}`"
    );
    Ok(tip)
}
