//! The ONE canonical `cargo install` destination, plus the cargo-ownership
//! guard that lets a downloader-placed binary be overwritten by cargo (#4964).
//!
//! Why: five modules hand-rolled "read `CARGO_HOME`, else `~/.cargo/bin`" with
//! four subtly different fallbacks — `trusty-installer`'s `sign.rs`,
//! `install.rs`, `self_update.rs`, and `upgrade.rs`, plus this crate's own
//! [`candidate_bin_dirs`]. Divergent copies of one rule are how `install.sh:52`
//! and `sign.rs:123` came to disagree about where binaries live (#4964). One
//! resolver removes the class.
//!
//! What: [`canonical_bin_dir_from`] is the pure rule (`<CARGO_HOME>/bin` when
//! `CARGO_HOME` is set and non-empty, else `<home>/.cargo/bin`);
//! [`canonical_bin_dir`] is the env-reading shell. [`candidate_bin_dirs`] keeps
//! the READ-side probe order (cargo dir first, then `~/.local/bin`) and now
//! derives its cargo entry from the same rule. [`DisplacedBinary`] implements
//! the Phase-2 cargo-ownership fix: `cargo install` refuses to overwrite a
//! binary Cargo does not own (exit 101, "Add --force to overwrite"), so an
//! untracked destination file is renamed aside before the cargo call and
//! restored if that call fails.
//!
//! Test: `canonical_bin_dir_*`, `candidate_bin_dirs_*`,
//! `cargo_tracked_binaries_*`, `displace_*` in `update/tests.rs`.

use std::path::{Path, PathBuf};

/// Cargo's private record of which binaries it installed, relative to
/// `$CARGO_HOME`.
///
/// Why: it is the only way to tell a cargo-owned binary (which `cargo install`
/// happily replaces, printing `Replacing …`) from a downloader-placed one
/// (which it refuses to touch). The Phase-2 guard must move only the latter.
const CRATES2_JSON: &str = ".crates2.json";

/// Suffix for the aside-copy a [`DisplacedBinary`] renames the destination to.
///
/// Why: the rename must land in the SAME directory to stay atomic and to stay
/// on the same filesystem, so the aside name is a sibling, not a temp-dir path.
/// The leading dot keeps it out of a casual `ls` if a crash ever strands one.
const DISPLACED_SUFFIX: &str = ".trusty-displaced";

/// Resolve the ONE canonical `cargo install` destination from explicit inputs.
///
/// Why (#4964): `cargo install` writes `$CARGO_HOME/bin`, and shipping the
/// literal `~/.cargo/bin` reproduces the two-directory split under a new name
/// for anyone with `CARGO_HOME` set. Taking `home`/`cargo_home` as parameters
/// rather than reading the environment keeps the rule testable without
/// mutating process-global state under a parallel harness.
///
/// What: `<cargo_home>/bin` when `cargo_home` is `Some` and non-empty,
/// otherwise `<home>/.cargo/bin`; `None` when neither input can supply a path.
/// An EMPTY `CARGO_HOME` is treated as unset — `PathBuf::from("").join("bin")`
/// is the relative path `bin`, which is never an install directory.
///
/// A non-empty but RELATIVE `CARGO_HOME` is passed through as given, so the
/// result is relative too. "Canonical" here means "the one agreed rule", not
/// [`std::path::Path::canonicalize`] — nothing is resolved against the working
/// directory. That matches what `cargo` itself does with a relative
/// `CARGO_HOME` and what all four resolvers this replaced did, so rejecting it
/// would be a behaviour change rather than a fix; it is called out because the
/// name invites the other reading (#4964 review).
///
/// Test: `canonical_bin_dir_from_honours_cargo_home`,
/// `canonical_bin_dir_from_ignores_empty_cargo_home`,
/// `canonical_bin_dir_from_falls_back_to_dot_cargo`,
/// `canonical_bin_dir_from_is_none_without_either`.
pub fn canonical_bin_dir_from(home: Option<&Path>, cargo_home: Option<&str>) -> Option<PathBuf> {
    match cargo_home {
        Some(h) if !h.is_empty() => Some(PathBuf::from(h).join("bin")),
        _ => home.map(|h| h.join(".cargo").join("bin")),
    }
}

/// [`canonical_bin_dir_from`] over the live environment.
///
/// Why: every writer and every "where did this land" lookup must agree on one
/// answer; this is that answer for production code.
/// What: reads `CARGO_HOME` and [`dirs::home_dir`] and delegates.
/// Test: the rule is tested via [`canonical_bin_dir_from`]; this wrapper is the
/// side-effecting shell.
pub fn canonical_bin_dir() -> Option<PathBuf> {
    canonical_bin_dir_from(
        dirs::home_dir().as_deref(),
        std::env::var("CARGO_HOME").ok().as_deref(),
    )
}

/// Resolve the ordered list of directories a binary might have been installed
/// into, given an optional home directory and `CARGO_HOME` value.
///
/// Why: `cargo install` and the prebuilt-download installer path
/// (`trusty-installer::download::default_install_dir`, `~/.local/bin`) place
/// binaries in different directories, and the cargo path honours a
/// `$CARGO_HOME` override (issue #1771). This is the READ side of that split —
/// it stays multi-entry until #4964 Phase 3 flips the write destination, at
/// which point it collapses to one.
///
/// What: returns, in priority order: [`canonical_bin_dir_from`]'s answer, then
/// `<home>/.local/bin` (the prebuilt installer's default). Entries that require
/// `home` are omitted when `home` is `None`.
///
/// Test: `candidate_bin_dirs_prefers_cargo_home_override`,
/// `candidate_bin_dirs_falls_back_to_dot_cargo`,
/// `candidate_bin_dirs_includes_local_bin`,
/// `candidate_bin_dirs_empty_without_home_or_cargo_home`.
pub(crate) fn candidate_bin_dirs(home: Option<&Path>, cargo_home: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // #4964: the cargo entry comes from the ONE canonical resolver; the list
    // itself is deliberately NOT collapsed here (that is Phase 3).
    if let Some(dir) = canonical_bin_dir_from(home, cargo_home) {
        dirs.push(dir);
    }
    if let Some(home) = home {
        dirs.push(home.join(".local").join("bin"));
    }
    dirs
}

/// Whether Cargo's `.crates2.json` records `binary` as one it installed.
///
/// Why (#4964 Phase 2): `cargo install` refuses to overwrite a binary in the
/// destination that its own metadata does not list, exiting 101 with
/// "Add --force to overwrite". Cargo-owned binaries must NOT be touched — cargo
/// replaces those correctly on its own — so the guard needs to distinguish the
/// two, and the file's `installs.<pkg>.bins` arrays are the record.
///
/// What: parses `contents` as JSON and returns `true` when any
/// `installs.<key>.bins` array contains `binary`. Malformed or absent JSON
/// reads as "nothing is tracked" (`false`) — the conservative direction here,
/// because the only consequence is that the guard renames a file aside and
/// restores it, whereas a false `true` leaves the exit-101 failure in place.
///
/// Test: `cargo_tracked_binaries_reads_bins_arrays`,
/// `cargo_tracked_binaries_treats_garbage_as_untracked`.
pub(crate) fn is_cargo_tracked(contents: &str, binary: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(contents) else {
        return false;
    };
    let Some(installs) = value.get("installs").and_then(|v| v.as_object()) else {
        return false;
    };
    installs.values().any(|entry| {
        entry
            .get("bins")
            .and_then(|b| b.as_array())
            .is_some_and(|bins| bins.iter().any(|b| b.as_str() == Some(binary)))
    })
}

/// A destination binary that was renamed aside so `cargo install` could write
/// over it, holding enough state to put it back.
///
/// Why (#4964 Phase 2): once every writer targets `$CARGO_HOME/bin` (Phase 3),
/// the file `cargo install` wants to write is routinely one the DOWNLOADER
/// placed, which Cargo will not overwrite. Deleting it outright would leave the
/// machine with no binary at all when the cargo build then fails; renaming it
/// aside makes the operation reversible.
///
/// What: [`DisplacedBinary::displace`] renames `<dir>/<binary>` to a sibling
/// aside-name and returns the handle; [`DisplacedBinary::commit`] discards the
/// aside copy after a successful install; [`DisplacedBinary::restore`] puts it
/// back after a failed one.
///
/// A handle that reaches [`Drop`] without either call RESTORES — so an early
/// return, a `?`, a panic, or a plain `let _ = displace(…)` leaves a binary at
/// the destination rather than nothing. (An earlier revision of this doc
/// claimed the type-checker enforced that; it did not, and `let _ =` stranded
/// the aside copy silently. `Drop` is what makes the sentence true.) The one
/// failure this cannot cover is the process dying mid-build — see
/// [`DisplacedBinary::displace`]'s self-heal.
///
/// Test: `displace_moves_an_untracked_binary_aside`,
/// `displace_leaves_a_cargo_tracked_binary_alone`,
/// `displace_is_a_noop_when_the_destination_is_absent`,
/// `displaced_restore_puts_the_original_back`,
/// `displaced_commit_removes_the_aside_copy`,
/// `displaced_drop_without_commit_or_restore_puts_the_binary_back`.
#[derive(Debug)]
#[must_use = "an unresolved DisplacedBinary restores on drop; call commit() after a \
              successful install or restore() after a failed one"]
pub(crate) struct DisplacedBinary {
    /// Where the binary was, and where [`DisplacedBinary::restore`] puts it back.
    original: PathBuf,
    /// The sibling path it currently lives at.
    aside: PathBuf,
    /// Whether [`DisplacedBinary::commit`] or [`DisplacedBinary::restore`] ran,
    /// so [`Drop`] knows there is nothing left to undo.
    resolved: bool,
}

impl DisplacedBinary {
    /// Rename `<bin_dir>/<binary>` aside when it exists and Cargo does not own
    /// it; otherwise do nothing.
    ///
    /// Why: see the type doc. The tracked check is what keeps this from
    /// stealing a binary another cargo-installed package owns — cargo replaces
    /// those itself and never reports the ownership conflict for them.
    ///
    /// 🔴 It also SELF-HEALS a strand left by a process that died between the
    /// rename and the resolution. `Drop` covers a panic or an early return, but
    /// not a SIGINT (Ctrl-C reaches the whole process group during an inherited
    /// `cargo install`) or a kill — and a `cargo install` build sits in that
    /// window for minutes. Without reconciliation the aside copy is permanent:
    /// the destination is gone, so the `symlink_metadata` check below returns
    /// `None` on every later run and nothing ever puts it back. For the four
    /// in-daemon callers that destination can be the daemon's own
    /// `ProgramArguments[0]`, so launchd's KeepAlive respawn would fail forever.
    ///
    /// What: first, if the destination is absent and an aside copy is present,
    /// renames the aside copy back — the strand above, reconciled before any
    /// decision is made. Then returns `None` (nothing displaced, nothing to
    /// undo) when the destination does not exist, when `crates2_json` records
    /// `binary` as cargo-installed, or when the rename itself fails (a guard
    /// that cannot act must never block the install). Otherwise renames to
    /// `<bin_dir>/.<binary>.trusty-displaced` — a SIBLING, so the rename is
    /// atomic and same-filesystem — and returns the handle.
    ///
    /// Test: `displace_moves_an_untracked_binary_aside`,
    /// `displace_leaves_a_cargo_tracked_binary_alone`,
    /// `displace_is_a_noop_when_the_destination_is_absent`,
    /// `displace_reclaims_a_strand_left_by_an_interrupted_run`.
    pub(crate) fn displace(bin_dir: &Path, crates2_json: &Path, binary: &str) -> Option<Self> {
        let original = bin_dir.join(binary);
        let aside = bin_dir.join(format!(".{binary}{DISPLACED_SUFFIX}"));
        // #4964: reconcile an interrupted earlier run before deciding anything
        // — see this function's doc for why nothing else ever would.
        if std::fs::symlink_metadata(&original).is_err()
            && std::fs::symlink_metadata(&aside).is_ok()
        {
            match std::fs::rename(&aside, &original) {
                Ok(()) => tracing::warn!(
                    binary,
                    original = %original.display(),
                    "reclaimed a binary left displaced by an interrupted earlier install"
                ),
                Err(e) => tracing::error!(
                    binary,
                    aside = %aside.display(),
                    error = %e,
                    "a binary is stranded at the aside path and could not be reclaimed — \
                     move it back by hand"
                ),
            }
        }
        // `symlink_metadata` (not `exists`) so a dangling symlink — which
        // cargo also refuses to overwrite — is still displaced.
        if std::fs::symlink_metadata(&original).is_err() {
            return None;
        }
        let tracked = std::fs::read_to_string(crates2_json)
            .map(|c| is_cargo_tracked(&c, binary))
            .unwrap_or(false);
        if tracked {
            tracing::debug!(
                binary,
                "destination binary is cargo-tracked; leaving it for cargo to replace"
            );
            return None;
        }
        if let Err(e) = std::fs::rename(&original, &aside) {
            tracing::warn!(
                binary,
                error = %e,
                "could not move the untracked destination binary aside; \
                 `cargo install` may refuse to overwrite it"
            );
            return None;
        }
        tracing::info!(
            binary,
            aside = %aside.display(),
            "moved cargo-untracked destination binary aside for `cargo install` (#4964)"
        );
        Some(Self {
            original,
            aside,
            resolved: false,
        })
    }

    /// Discard the aside copy after a successful `cargo install`.
    ///
    /// Why: cargo has written a fresh binary at `original`; the aside copy is
    /// now dead weight and must not be left behind to confuse a later run.
    /// What: best-effort `remove_file`; a failure is logged, never propagated —
    /// the install itself succeeded and must not be reported as failed.
    /// Test: `displaced_commit_removes_the_aside_copy`.
    pub(crate) fn commit(mut self) {
        self.resolved = true;
        if let Err(e) = std::fs::remove_file(&self.aside) {
            tracing::warn!(
                aside = %self.aside.display(),
                error = %e,
                "could not remove the displaced binary copy after a successful install"
            );
        }
    }

    /// Put the original binary back after a failed `cargo install`.
    ///
    /// Why: the whole point of renaming rather than deleting — a failed build
    /// must leave the machine exactly as it found it, with a working binary,
    /// not with nothing installed.
    /// What: renames the aside copy back over `original`. A failure is logged
    /// at ERROR with both paths, because the operator now has a binary in a
    /// place they do not expect and needs to be told where.
    /// Test: `displaced_restore_puts_the_original_back`.
    pub(crate) fn restore(mut self) {
        self.resolved = true;
        self.restore_in_place();
    }

    /// The rename half of [`DisplacedBinary::restore`], usable from [`Drop`].
    ///
    /// Why: `Drop` gets `&mut self` and cannot call a `self`-consuming method,
    /// but both paths must put the binary back the same way.
    /// What: renames the aside copy over `original`. A failure is logged at
    /// ERROR with both paths, because the operator now has a binary in a place
    /// they do not expect and needs to be told where.
    /// Test: `displaced_restore_puts_the_original_back`,
    /// `displaced_drop_without_commit_or_restore_puts_the_binary_back`.
    fn restore_in_place(&mut self) {
        if let Err(e) = std::fs::rename(&self.aside, &self.original) {
            tracing::error!(
                aside = %self.aside.display(),
                original = %self.original.display(),
                error = %e,
                "`cargo install` failed AND the displaced binary could not be restored — \
                 move it back by hand"
            );
        } else {
            tracing::info!(
                original = %self.original.display(),
                "`cargo install` failed; restored the displaced binary"
            );
        }
    }
}

/// Restore an unresolved handle rather than strand the binary.
///
/// Why (#4964): the type doc promises a caller cannot lose the destination
/// binary by forgetting to resolve the handle. Nothing in the type system
/// delivers that — `let _ = displace(…)` compiles, and so does any `?` or panic
/// between the rename and the resolution. `Drop` is what makes the promise
/// real; the guard's whole purpose is that a failure leaves a working binary in
/// place.
/// What: calls [`DisplacedBinary::restore_in_place`] unless
/// [`DisplacedBinary::commit`] or [`DisplacedBinary::restore`] already ran.
/// Test: `displaced_drop_without_commit_or_restore_puts_the_binary_back`.
impl Drop for DisplacedBinary {
    fn drop(&mut self) {
        if !self.resolved {
            self.restore_in_place();
        }
    }
}

/// Displace the canonical destination for `binary`, resolving both the bin dir
/// and `.crates2.json` from the live environment.
///
/// Why: the production entry point for [`DisplacedBinary::displace`]. Kept
/// separate from the pure three-argument form so every decision the guard makes
/// stays unit-testable against a temp `CARGO_HOME` fixture.
/// What: resolves [`canonical_bin_dir`], derives `$CARGO_HOME/.crates2.json` as
/// its parent's sibling, and delegates. Returns `None` when the bin dir cannot
/// be resolved at all.
/// Test: every decision is covered against a synthetic `CARGO_HOME` at the
/// three-argument form — `displace_moves_an_untracked_binary_aside`,
/// `displace_leaves_a_cargo_tracked_binary_alone`,
/// `displace_is_a_noop_when_the_destination_is_absent`. This wrapper is the
/// env-reading shell.
pub(crate) fn displace_untracked_destination(binary: &str) -> Option<DisplacedBinary> {
    let bin_dir = canonical_bin_dir()?;
    let crates2_json = bin_dir.parent()?.join(CRATES2_JSON);
    DisplacedBinary::displace(&bin_dir, &crates2_json, binary)
}
