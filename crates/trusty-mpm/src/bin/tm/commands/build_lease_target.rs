//! Which target directory a leased build runs in (split from `build_lease.rs`
//! for the SLOC cap, #10215).
//!
//! Why: the lease's slot plan ([`TargetPlan`]) becomes a real directory only
//! once a slot is held; seeding it, guarding it against another checkout's
//! fingerprints and naming it to the agent belong together.
//! What: [`target_dir`] seeds and returns the slot directory, [`announce_slot`]
//! names it on stderr.
//! Test: `tests/tm_build_lease.rs`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use trusty_mpm::core::build_lease::keep_guard::{CheckoutLock, lock_dir, lock_for_checkout};
use trusty_mpm::core::build_lease::marker_seal::seal_marker;
use trusty_mpm::core::build_lease::stale_guard::{
    Invalidation, checkout_root, invalidate_if_checkout_changed, workspace_packages,
};
use trusty_mpm::core::build_lease::target_dir::{TargetPlan, cargo_own_target_dir};
use trusty_mpm::core::builder_slot_pool::SlotPool;

/// Name the slot directory that replaced a shared `CARGO_TARGET_DIR`.
///
/// Why: the build gets the slot through its own environment, but the agent
/// that ran it still holds the shared `CARGO_TARGET_DIR` from `.envrc`, or a
/// slot path a brief named. Its next `$CARGO_TARGET_DIR/debug/<bin>` would run
/// another worktree's binary (#8261 round 5).
/// What: one stderr line, `slot N — CARGO_TARGET_DIR=<dir>`, only when the
/// plan replaced the directory; a kept or unset one prints nothing. Names the
/// directory as exclusive only while THIS lease holds it (critic MEDIUM,
/// round 6): another checkout can win the same slot once this build's flock
/// releases and rebuild `debug/<bin>` there. #8831: it restates the
/// `CLAUDE.md` rule's one exception, so the notice and the rule never read as
/// two contradictory instructions.
/// #10215: an unset `CARGO_TARGET_DIR` replaced in a linked worktree is named
/// the same way.
/// Test: `a_subagents_leased_build_runs_in_its_slot_directory`,
/// `an_unset_target_dir_in_a_linked_worktree_builds_in_a_slot_10215`.
pub(super) fn announce_slot(plan: &TargetPlan, slot: u32, target: Option<&str>) {
    // #12656: the install lane names its private directory.
    if let (TargetPlan::Install, Some(dir)) = (plan, target) {
        eprintln!(
            "tm build-lease: slot {slot} — this install has no slot pool (no checkout), so it \
             builds in the private directory CARGO_TARGET_DIR={dir}, which the lease removes \
             when the build ends (#12656)."
        );
        return;
    }
    let replaced = matches!(plan, TargetPlan::Slot { .. } | TargetPlan::UnsetSlot { .. });
    if let (true, Some(dir)) = (replaced, target) {
        eprintln!(
            "tm build-lease: slot {slot} — CARGO_TARGET_DIR={dir} for this build; its \
             binaries are under that directory, not the inherited one, and are exclusively \
             this build's only while the lease is held — once it releases, another checkout \
             can win the same slot and rebuild debug/<bin> there (#8261). Never override \
             CARGO_TARGET_DIR EXCEPT with this granted slot: the lease sets it for this build, \
             so the command needs no override of its own."
        );
    }
}

/// The `CARGO_TARGET_DIR` for this build, seeding the slot directory if new.
///
/// What: `Ok(None)` leaves cargo's own choice; `Ok(Some(dir))` sets `dir`.
/// #9239: the seed is bounded by `seed_wait` (the lease wait); past it the
/// slot starts cold. A slot is handed out only when its seed has committed.
/// `Err` when the build would otherwise run in a SHARED target directory
/// because its slot directory cannot be made or its stale fingerprints cannot
/// be cleared — the caller refuses instead (#8261, owner ruling 2026-09-21: an
/// unsafe target never admits). #10215: an [`TargetPlan::UnsetSlot`] whose
/// slot cannot be used falls back to cargo's own directory with a warning,
/// since nothing shared is at stake.
/// Test: `an_unusable_slot_directory_refuses_instead_of_sharing`,
/// `a_busy_orphan_slot_is_not_reused` in `tests/tm_build_lease.rs`,
/// `an_unset_target_dir_in_a_linked_worktree_builds_in_a_slot_10215`.
pub(super) fn target_dir(
    plan: &TargetPlan,
    slot: u32,
    cwd: &Path,
    seed_wait: Duration,
) -> Result<Option<String>, String> {
    let (pool, clone_from) = match plan {
        TargetPlan::Keep(dir) => return Ok(Some(dir.clone())),
        TargetPlan::Slot { pool, clone_from } => (pool, clone_from),
        TargetPlan::UnsetSlot { pool, clone_from } => {
            // #10215: nothing was inherited, so no shared-directory clause.
            return Ok(slot_dir(pool, clone_from, slot, cwd, seed_wait, "")
                .inspect_err(|why| {
                    eprintln!(
                        "tm build-lease: WARNING no CARGO_TARGET_DIR was set and slot {slot} is \
                         unusable, so this build runs in cargo's own target directory (#10215) \
                         — {why}"
                    );
                })
                .ok());
        }
        TargetPlan::Refuse(why) => return Err(why.clone()),
        // #12656: a source install builds in a private directory of its own.
        TargetPlan::Install => return install_dir().map(Some),
        _ => return Ok(None),
    };
    slot_dir(pool, clone_from, slot, cwd, seed_wait, SHARED_CLAUSE).map(Some)
}

/// A fresh private target directory for a [`TargetPlan::Install`] build.
///
/// Why: a git or registry `cargo install` has no slot pool, and the inherited
/// shared directory must not be its target (#12656).
/// What: a new, empty directory under the system temp dir, which no other
/// build names; [`discard_install_dir`] removes it once the build ends.
/// `Err` names why it could not be made, and the caller refuses.
/// Test: `a_cargo_install_git_outside_a_workspace_takes_the_install_lane_12656`.
pub(super) fn install_dir() -> Result<String, String> {
    tempfile::Builder::new()
        .prefix("tm-build-lease-install-")
        .tempdir()
        .map(|dir| dir.keep().display().to_string())
        .map_err(|err| format!("could not make a private install directory: {err}"))
}

/// Remove the [`install_dir`] an install-lane build ran in (#12656).
///
/// What: a no-op for every other plan; a failed removal is named on stderr
/// and never changes the build's exit status.
pub(super) fn discard_install_dir(plan: &TargetPlan, target: Option<&str>) {
    let (TargetPlan::Install, Some(dir)) = (plan, target) else {
        return;
    };
    if let Err(err) = std::fs::remove_dir_all(dir) {
        eprintln!("tm build-lease: WARNING could not remove the install directory {dir}: {err}");
    }
}

/// Appended to a seed failure when the build inherited a SHARED directory.
const SHARED_CLAUSE: &str = ", and the inherited CARGO_TARGET_DIR is a shared target directory, \
                             which concurrent worktrees overwrite. Repair the slot pool root \
                             (`builders.slot_pool_root`, see `tm doctor`) or set a private \
                             CARGO_TARGET_DIR for this build";

/// Seed slot `slot` of `pool` and return its directory.
///
/// What: the seed and stale-fingerprint steps of [`target_dir`]; `Err` names
/// why the slot directory cannot be used, a seed failure followed by
/// `seed_clause`.
fn slot_dir(
    pool: &SlotPool,
    clone_from: &Option<PathBuf>,
    slot: u32,
    cwd: &Path,
    seed_wait: Duration,
    seed_clause: &str,
) -> Result<String, String> {
    let path = pool.slot_path(slot);
    if pool.committed(slot).is_none() {
        eprintln!(
            "tm build-lease: seeding slot {slot} from the shared target directory, bounded at \
             {}s; past that it starts cold (#9239). `tm build-lease status` shows the seed.",
            seed_wait.as_secs()
        );
    }
    let seeded =
        tokio::task::block_in_place(|| pool.seed_within(slot, clone_from.as_deref(), seed_wait));
    let dir = seeded.map(|(dir, _)| dir).map_err(|err| {
        format!(
            "slot directory {} is unusable ({err}){seed_clause}",
            path.display()
        )
    })?;
    // #9239: never a staging tree, never an uncommitted seed.
    if pool.committed(slot).as_ref() != Some(&dir) {
        return Err(format!(
            "slot directory {} has no committed seed, so no build runs in it (#9239); \
             `tm build-lease status` shows the slot",
            dir.display()
        ));
    }
    guard_against_stale_builds(&dir, cwd)?;
    Ok(dir.display().to_string())
}

/// Own the directory a non-slot build runs in, exclusively, for its life.
///
/// Why: a slot is guarded in [`slot_dir`] and owned by its flock; a kept
/// directory (#11661) or cargo's own `target/` (#8692, #9223) was not, so a
/// second build could replace binaries the first's tests run, or hand another
/// checkout's test binaries to a gate.
/// What: a [`TargetPlan::Keep`] directory is locked by [`lock_for_checkout`],
/// which also clears another checkout's fingerprints. An `Unset` plan, or an
/// `UnsetSlot` that fell back to cargo's own directory (`target` is `None`),
/// locks [`cargo_own_target_dir`] with [`lock_dir`]; no `Cargo.toml` above
/// `cwd` owns nothing. `Ok(Some((dir, lock)))` holds `dir` until the build
/// exits; `Ok(None)` for every other plan; `Err` names why the build must not
/// run there, an unreadable lock or manifest included (#8692 Q1).
/// Test: `a_kept_target_dir_last_built_by_another_checkout_rebuilds_11661`,
/// `an_unreadable_target_dir_lock_refuses_the_build_8692`.
pub(super) fn guard_owned_dir(
    plan: &TargetPlan,
    target: Option<&str>,
    cwd: &Path,
    wait: Duration,
) -> Result<Option<(String, CheckoutLock)>, String> {
    match plan {
        TargetPlan::Keep(dir) => {
            let root = checkout_root(cwd);
            let (lock, invalidation) = tokio::task::block_in_place(|| {
                lock_for_checkout(Path::new(dir), &root, wait, || workspace_packages(&root))
            })?;
            report_cleared(Path::new(dir), &invalidation);
            Ok(Some((dir.clone(), lock)))
        }
        // #8692: cargo's own `target/` is owned like a kept directory.
        TargetPlan::Unset | TargetPlan::UnsetSlot { .. } if target.is_none() => {
            let Some(dir) = cargo_own_target_dir(cwd)? else {
                return Ok(None);
            };
            let lock = tokio::task::block_in_place(|| lock_dir(&dir, wait))?;
            Ok(Some((dir.display().to_string(), lock)))
        }
        _ => Ok(None),
    }
}

/// Seal the target directory's last-checkout marker once the build ended.
///
/// Why (#11661): the next lease of this checkout trusts the directory only
/// while the seal matches its fingerprints, so a build outside the lease
/// cannot pass as this checkout. What: the slot directory, or the kept one;
/// nothing for cargo's own `./target`. A failure is named on stderr and
/// leaves the marker unsealed or stale, so the next lease clears.
/// Test: `an_unleased_build_of_another_checkout_cannot_pass_as_this_one_11661`.
pub(super) fn seal_after_build(plan: &TargetPlan, target: Option<&str>, cwd: &Path) {
    let dir = match plan {
        TargetPlan::Keep(dir) => Some(dir.as_str()),
        TargetPlan::Slot { .. } | TargetPlan::UnsetSlot { .. } => target,
        _ => None,
    };
    let Some(dir) = dir else {
        return;
    };
    let root = checkout_root(cwd);
    if let Err(why) = tokio::task::block_in_place(|| seal_marker(Path::new(dir), &root)) {
        eprintln!(
            "tm build-lease: WARNING could not seal {dir} ({why}); the next lease there clears \
             this checkout's fingerprints (#11661)."
        );
    }
}

/// Name a clear on stderr; nothing for an unchanged checkout.
fn report_cleared(dir: &Path, invalidation: &Invalidation) {
    if let Invalidation::Cleared {
        previous,
        removed,
        all,
    } = invalidation
    {
        eprintln!(
            "tm build-lease: {} last built {}; cleared {removed} {} fingerprint(s) so this \
             checkout's crates rebuild instead of reading as Fresh (#8261).",
            dir.display(),
            previous.as_deref().unwrap_or("an unrecorded checkout"),
            if *all {
                "(ALL — the package list was unreadable)"
            } else {
                "workspace-package"
            },
        );
    }
}

/// Clear the slot's workspace fingerprints when it last built another checkout.
///
/// Why: see `trusty_mpm::core::build_lease::stale_guard` — without this a
/// slot shared in turn by two worktrees can report the second one "Fresh" and
/// hand back the first one's binary. A fingerprint that cannot be cleared is
/// an `Err`: the slot is not used (#8261 round 3).
fn guard_against_stale_builds(slot_dir: &Path, cwd: &Path) -> Result<(), String> {
    let root = checkout_root(cwd);
    let result = tokio::task::block_in_place(|| {
        invalidate_if_checkout_changed(slot_dir, &root, || workspace_packages(&root))
    });
    report_cleared(slot_dir, &result?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// #12656 (fail-open check): an install directory under a read-only
    /// parent cannot be removed; discarding it returns (a warning, never a
    /// panic or an error the build status could take), and the directory
    /// stays. Another plan's directory is never touched. The WARNING line and
    /// the kept status are asserted end to end by
    /// `an_unremovable_install_dir_warns_and_keeps_the_build_status_12656`.
    #[test]
    fn an_unremovable_install_dir_is_only_warned_about_12656() {
        let tmp = tempfile::tempdir().expect("tmp");
        let dir = tmp.path().join("install");
        let locked = dir.join("locked");
        std::fs::create_dir_all(&locked).expect("dir");
        std::fs::write(locked.join("artifact"), "x").expect("file");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let dir_str = dir.display().to_string();
        discard_install_dir(&TargetPlan::Install, Some(&dir_str));
        let survived = locked.join("artifact").exists();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).expect("restore");
        assert!(survived, "the read-only parent kept the artifact");
        discard_install_dir(&TargetPlan::Unset, Some(&dir_str));
        assert!(dir.exists(), "only the install lane's directory is removed");
        discard_install_dir(&TargetPlan::Install, Some(&dir_str));
        assert!(!dir.exists(), "a removable install directory is removed");
    }
}
