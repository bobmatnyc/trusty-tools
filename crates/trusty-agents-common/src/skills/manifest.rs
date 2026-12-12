//! Ownership manifest for deployed skill files.
//!
//! Why: the skill deploy step writes skill `.md` files into `~/.claude/skills/`,
//! a directory the user may also drop their own skills into. trusty-mpm must
//! never clobber a user-owned or user-modified file, so it records exactly
//! which files it manages and the content it wrote — mirroring the agent
//! manifest but kept separate so the two ownership records never collide.
//! Moved to trusty-agents-common (#2892, #2818) from
//! `trusty-mpm::core::skill_manifest` so a second harness (trusty-code) can
//! reuse the same ownership ledger; `trusty-mpm` re-exports every item here
//! from `core::skill_manifest` for source compatibility. Reuses
//! [`crate::agents::manifest::ManifestError`]/`atomic_write`/`checksum` rather
//! than defining a second self-contained error type, since the skill manifest
//! needs exactly the same two failure modes (IO + JSON) the agent manifest
//! already carries.
//! What: [`SkillManifest`] is a JSON document (`.trusty-mpm-skills-manifest.json`)
//! mapping each deployed filename to a [`SkillManifestEntry`] holding a sha256
//! checksum and the deploy timestamp.
//! Test: `cargo test -p trusty-agents-common skills::manifest` covers
//! load-of-missing, round-trip save/load, and checksum matching.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::agents::manifest::{
    ManifestError, Result, atomic_write, checksum, serialize_sorted, with_ledger_lock,
};

/// Filename of the skill manifest within a target directory.
pub const SKILL_MANIFEST_FILE: &str = ".trusty-mpm-skills-manifest.json";

/// Sidecar lock-file path serialising one directory's skill ledger.
///
/// Why (#4881): named once so the lock helper and any future repair tooling
/// cannot disagree about which file serialises a skill deploy directory. Locking
/// the ledger document itself would not work — the lock would be lost across the
/// `rename` that publishes each new version, because the renamed-over inode (and
/// any lock held on it) is discarded. A stable sidecar survives every publish.
/// Same reasoning and convention as [`crate::agents::manifest::manifest_lock_path`].
/// What: `<dir>/.trusty-mpm-skills-manifest.json.lock`.
/// Test: `skill_manifest_lock_path_is_a_sidecar`.
pub fn skill_manifest_lock_path(target_dir: &Path) -> std::path::PathBuf {
    target_dir.join(format!("{SKILL_MANIFEST_FILE}.lock"))
}

/// Run `f` holding the exclusive cross-process lock on `target_dir`'s skill ledger.
///
/// Why (#4881): the skill deploy cycle is load manifest → write skill files →
/// save manifest, and four separate writers run it against the SAME directory —
/// a session launch's deploy, `sync-assets`, `tm catalog apply`'s deploy+prune,
/// and (since #4882) the project-tier deploy triggered by a version change. Two
/// concurrent writers each read the ledger before either writes, so the second
/// `save` publishes a document missing the first's entries. The file a lost
/// entry described still holds the newer bytes, so its recorded checksum now
/// names an OLDER revision than what is on disk, and
/// [`crate::skills::deployer`]'s `deploy_one_file` reads that mismatch as "the
/// user hand-edited this" and skips the file from then on — a skill nobody
/// touched, frozen against every future update. Three such skills were measured
/// frozen on 2026-08-05 with zero hand-authored content in any of them. An
/// in-process `Mutex` cannot fix it, because the writers are separate processes.
///
/// What: delegates to [`with_ledger_lock`] on [`skill_manifest_lock_path`]. `f`
/// must perform the WHOLE load-modify-save cycle — the lost-update window opens
/// at the load, not at the save.
///
/// Advisory and not reentrant; see [`with_ledger_lock`] for the full contract.
/// Test: `skill_manifest_lock_serialises_concurrent_writers`,
/// `skill_manifest_lock_releases_so_a_second_acquisition_succeeds`.
pub fn with_skill_manifest_lock<T, E, F>(target_dir: &Path, f: F) -> std::result::Result<T, E>
where
    E: From<ManifestError>,
    F: FnOnce() -> std::result::Result<T, E>,
{
    with_ledger_lock(&skill_manifest_lock_path(target_dir), f)
}

/// Outcome of a compare-and-swap manifest save.
///
/// Why (#4881): a merge means an UNLOCKED writer published between this
/// writer's load and its save. The ledger is intact either way, but the
/// condition is worth a log line — it says the advisory lock was bypassed.
/// `#[must_use]` keeps that answer from being silently dropped.
/// What: `Written` when the snapshot was still current; `Merged` when a
/// concurrent writer's entries were folded in first. Both mean the file now
/// holds the published ledger. Since #12443 that may be because its bytes
/// already matched, in which case nothing was rewritten; there is still no
/// variant meaning "not published".
/// Test: `skill_manifest_save_merging_folds_in_a_concurrent_writer`,
/// `skill_manifest_save_merging_writes_only_changed_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub enum SkillManifestSave {
    /// The snapshot was current; the manifest was written as-is.
    Written,
    /// A concurrent writer had published; its entries were folded in and the
    /// merged document written.
    Merged,
    /// The on-disk manifest existed but did not parse, so nothing could be
    /// merged from it; the caller's own ledger was published over it.
    OverwroteUnreadable,
}

/// Current on-disk skill manifest schema version.
const SKILL_MANIFEST_VERSION: u32 = 1;

/// One managed skill file's deployment record.
///
/// Why: deploy decisions ("safe to overwrite?", "user-modified?") need the
/// checksum of the content trusty-mpm last wrote.
/// What: the sha256 of the deployed content and the RFC3339 deploy time.
/// Test: `skill_manifest_round_trip`, `skill_manifest_checksum_matches`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillManifestEntry {
    /// sha256 hex digest of the deployed file content.
    pub checksum: String,
    /// RFC3339 timestamp of the deployment.
    pub deployed_at: String,
}

/// The set of skill files trusty-mpm owns in a target directory.
///
/// Why: gives the skill deployer a single source of truth for which files it
/// may safely overwrite without destroying user work.
/// What: a schema version plus a `filename -> entry` map.
/// Test: `skill_manifest_load_missing_returns_empty`, `skill_manifest_round_trip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillManifest {
    /// On-disk schema version.
    pub version: u32,
    /// Managed skills keyed by skill name / stem (e.g. `tm-doctor`, not `tm-doctor.md`).
    // #12443: sorted on disk so an unchanged ledger serializes to identical bytes.
    #[serde(serialize_with = "serialize_sorted")]
    pub managed: HashMap<String, SkillManifestEntry>,
}

impl Default for SkillManifest {
    fn default() -> Self {
        Self {
            version: SKILL_MANIFEST_VERSION,
            managed: HashMap::new(),
        }
    }
}

impl SkillManifest {
    /// Load the manifest from `target_dir`. Absent means empty; unreadable is an
    /// error.
    ///
    /// Why (#5626, [ADR-0045]): the empty manifest is a positive claim — every
    /// consumer reads it as "trusty-mpm owns nothing here", which licenses a
    /// deploy to write over files the ledger existed to protect and licenses a
    /// retirement to unrecord them. Only a genuinely ABSENT file establishes
    /// that claim. The previous `Err(_) => Self::default()` also returned it for
    /// `EACCES` on an unsearchable parent, a stale NFS handle, and a transient
    /// `EIO` — and `serde_json::from_str(..).unwrap_or_default()` returned it for
    /// a torn document, which is the very corruption
    /// [`SkillManifest::save_merging`] refuses to merge from. The sibling
    /// [`SkillManifest::read_parsed`] already drew this line for `save_merging`
    /// and its comment named the collapse wrong; this applies the same rule to
    /// the load every consumer actually calls.
    ///
    /// What: reads `<target_dir>/.trusty-mpm-skills-manifest.json`.
    /// `ErrorKind::NotFound` — a first-ever deploy — yields the empty default and
    /// no error. Every other I/O failure yields [`ManifestError::Io`] naming the
    /// path, and a document that does not parse yields [`ManifestError::Json`].
    /// The caller decides; no caller may substitute an empty ledger for the
    /// error, since that reinstates this defect one level up.
    /// Test: `skill_manifest_load_missing_returns_empty`,
    /// `skill_manifest_load_malformed_is_an_error`,
    /// `skill_manifest_load_unreadable_is_an_error`, `skill_manifest_round_trip`.
    ///
    /// [ADR-0045]: https://github.com/bobmatnyc/trusty-tools/blob/main/docs/adr/0045-distinguish-absent-from-undeterminable-on-destructive-paths.md
    pub fn load(target_dir: &Path) -> Result<Self> {
        let path = target_dir.join(SKILL_MANIFEST_FILE);
        match std::fs::read_to_string(&path) {
            Ok(raw) => Ok(serde_json::from_str(&raw)?),
            // #5626: NotFound is the ONLY failure that proves nothing is owned.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(ManifestError::Io(std::io::Error::new(
                e.kind(),
                format!("{path}: {e}", path = path.display()),
            ))),
        }
    }

    /// Persist the manifest to `<target_dir>/.trusty-mpm-skills-manifest.json`
    /// using an atomic write-temp-then-rename strategy.
    ///
    /// Why: a crash within the manifest write must not leave a half-written
    /// manifest on disk — that would silently reclassify managed skills as
    /// user-owned on the next deploy. The temp-then-rename pattern eliminates
    /// this window (same-filesystem rename is atomic on POSIX).
    /// What: creates `target_dir` if needed, serializes to pretty JSON with
    /// `managed` in sorted key order, and publishes it with [`atomic_write`] —
    /// which writes nothing when the bytes on disk already match (#12443).
    /// Test: `skill_manifest_round_trip`, `skill_manifest_save_is_atomic`,
    /// `skill_manifest_serializes_managed_in_sorted_key_order`.
    pub fn save(&self, target_dir: &Path) -> Result<()> {
        std::fs::create_dir_all(target_dir)?;
        let path = target_dir.join(SKILL_MANIFEST_FILE);
        let json = serde_json::to_string_pretty(self)?;
        atomic_write(&path, &json)?;
        Ok(())
    }

    /// Publish `self`, folding in anything a concurrent writer added since `base`.
    ///
    /// Why (#4881): defence in depth behind [`with_skill_manifest_lock`], which
    /// is ADVISORY and so protects only writers that take it — during a rollout
    /// the older installed `tm` binaries do not. Every caller writes SKILL FILES
    /// before it saves, which forces one invariant: **a save must never fail, or
    /// refuse, after files are on disk.** Bytes newer than the recorded checksum
    /// are precisely what `deployer::deploy_one_file` reads as a hand-edit and
    /// skips forever, so a refusal here would manufacture the freeze this issue
    /// exists to prevent — across the whole tier, not one file. Merging is also
    /// strictly better than a plain [`SkillManifest::save`]: a blind save drops
    /// the racing writer's entries and freezes ITS files instead.
    /// What: a three-way merge. When the on-disk manifest still equals `base`,
    /// writes `self` and returns [`SkillManifestSave::Written`]. Otherwise it
    /// starts from the CURRENT on-disk document and applies this run's delta
    /// relative to `base` — every key `self` added or changed is inserted, every
    /// key `base` had and `self` dropped is removed — then writes that and
    /// returns [`SkillManifestSave::Merged`]. Both outcomes publish. An absent
    /// file loads as the empty default, so a first-ever save compares equal.
    /// Publishing an unchanged ledger leaves the file untouched (#12443).
    ///
    /// The delta, not `self`, is what gets applied: `self` is `base` plus this
    /// run's changes, so replaying only the difference is what preserves the
    /// other writer's work instead of overwriting it.
    /// Test: `skill_manifest_save_merging_folds_in_a_concurrent_writer`,
    /// `skill_manifest_save_merging_applies_this_runs_removals`,
    /// `skill_manifest_save_merging_writes_only_changed_bytes`.
    pub fn save_merging(
        &self,
        target_dir: &Path,
        base: &SkillManifest,
    ) -> Result<SkillManifestSave> {
        // #4881 review: an UNPARSEABLE ledger is not an empty one. `load` maps
        // both to the default, and merging from that default would publish only
        // this run's delta — silently dropping every entry `base` holds, which
        // is the same fail-open shape (unreadable treated as absent) this method
        // exists to remove. Publishing `self` instead is exactly what a plain
        // `save` does, so this path is never worse than before the merge landed,
        // and the entries read at load time survive.
        let Some(on_disk) = Self::read_parsed(target_dir)? else {
            tracing::error!(
                target = %target_dir.display(),
                file = SKILL_MANIFEST_FILE,
                "the skill manifest could not be parsed — publishing this run's \
                 ledger over it; entries it may have held are unrecoverable"
            );
            self.save(target_dir)?;
            return Ok(SkillManifestSave::OverwroteUnreadable);
        };
        if on_disk == *base {
            self.save(target_dir)?;
            return Ok(SkillManifestSave::Written);
        }

        let mut merged = on_disk;
        merged.version = self.version;
        for (key, entry) in &self.managed {
            if base.managed.get(key) != Some(entry) {
                merged.managed.insert(key.clone(), entry.clone());
            }
        }
        for key in base.managed.keys() {
            if !self.managed.contains_key(key) {
                merged.managed.remove(key);
            }
        }
        merged.save(target_dir)?;
        Ok(SkillManifestSave::Merged)
    }

    /// Read the on-disk manifest, distinguishing "absent" from "unparseable".
    ///
    /// Why (#4881 review): [`SkillManifest::load`] collapses both into the empty
    /// default, which is right for a first-ever deploy and wrong for corruption
    /// — a merge that starts from "empty" because it could not read the file
    /// publishes a ledger missing everything the file held. Only
    /// [`SkillManifest::save_merging`] needs the distinction, so this stays
    /// private rather than adding a second public load API.
    /// What: `Ok(Some(default))` when the file is absent (nothing was ever
    /// deployed here), `Ok(Some(parsed))` when it reads, `Ok(None)` when it
    /// exists but does not parse. A non-`NotFound` I/O error propagates.
    /// Test: `skill_manifest_save_merging_over_a_corrupt_ledger_keeps_the_base`.
    fn read_parsed(target_dir: &Path) -> Result<Option<SkillManifest>> {
        match std::fs::read_to_string(target_dir.join(SKILL_MANIFEST_FILE)) {
            Ok(raw) => Ok(serde_json::from_str(&raw).ok()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Some(Self::default())),
            Err(e) => Err(e.into()),
        }
    }

    /// Whether `filename` is a trusty-mpm-managed skill file.
    ///
    /// Why: files absent from the manifest are user-owned and must never be
    /// touched by the deployer.
    /// What: returns `true` iff the manifest has an entry for `filename`.
    /// Test: `skill_manifest_is_managed`.
    pub fn is_managed(&self, filename: &str) -> bool {
        self.managed.contains_key(filename)
    }

    /// Whether `content` matches the checksum recorded for `filename`.
    ///
    /// Why: the deployer overwrites a managed file only when the deployed copy
    /// still matches what trusty-mpm last wrote; a mismatch means the user
    /// edited it.
    /// What: returns `true` iff `filename` is managed and `checksum(content)`
    /// equals the stored checksum.
    /// Test: `skill_manifest_checksum_matches`.
    pub fn checksum_matches(&self, filename: &str, content: &str) -> bool {
        self.managed
            .get(filename)
            .is_some_and(|entry| entry.checksum == checksum(content))
    }
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
