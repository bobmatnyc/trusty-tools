//! Incremental, cached directory-size index (#6926, DOC-73 §16.6 item 1).
//!
//! Why: the Disk dashboard renders every registered project and every worktree
//! under it as a sunburst. Measuring that cold on each load re-stats every file
//! in every `target/`, `node_modules/` and `.git/` in the workspace — the exact
//! cost DOC-73 §16.1 says a TiB-scale view cannot pay. Neither existing
//! primitive helps: `trusty_common::sys_metrics::dir_size_bytes` and this
//! crate's `worktree_reclaim::measure_bytes_until` both walk the whole tree on
//! every call and keep nothing.
//! What: [`DirSizeIndex`] caches two things — a per-ROOT total with a
//! timestamp, returned with zero syscalls inside [`IndexPolicy::max_age`], and
//! a per-DIRECTORY node (its own file bytes, its child directories, its mtime)
//! so a refresh re-reads only the directories that actually changed.
//! Test: `size_index_tests`.
//!
//! # The design, where the spec is silent
//!
//! DOC-73 §16.6 asks for "a background or on-demand cache mapping worktree path
//! to bytes-with-timestamp, refreshed incrementally rather than walking cold on
//! every load" and names no mechanism, cadence, or eviction rule. The choices
//! made here, and why:
//!
//! - **On-demand, not background.** Nothing schedules a walk. A caller asks for
//!   a path and either gets the cached total or pays for one incremental
//!   refresh. A background ticker would walk trees nobody is looking at.
//! - **Directory mtime is the invalidation signal.** A directory's mtime
//!   changes when an entry is created, deleted, or renamed inside it, so
//!   comparing it against the cached value tells us whether that directory's
//!   own listing can be reused. Revalidating a subtree therefore costs one
//!   `lstat` per DIRECTORY instead of one per FILE, which is the whole win: a
//!   `target/` with 200k files across 5k directories revalidates in 5k stats.
//!   fsevents was not used — it needs a running watcher, a daemon lifetime, and
//!   a recovery story for dropped events, none of which a
//!   measured-when-asked figure justifies.
//! - **A second, longer bound catches what mtime cannot.** Appending to an
//!   existing file changes that FILE's mtime, not its directory's, so
//!   mtime-only revalidation would never see a log or database file grow in
//!   place. [`IndexPolicy::node_max_age`] forces a node to be re-read once it
//!   is that old regardless of mtime, which bounds that staleness instead of
//!   leaving it unbounded.
//! - **The cadence is 60s**, matching the ticker `dir_size_bytes` already runs
//!   on for the daemon's `/health` `disk_bytes`. Callers that need to know how
//!   old a figure is read [`DirSize::measured_at`], which §16.5's
//!   `generated_at` field is for.
//! - **Monotonic clock for the cadence, wall clock for display.** Ages are
//!   compared with [`Instant`], so a clock jump cannot make a cached total look
//!   fresh forever; [`DirSize::measured_at`] is a [`SystemTime`] purely so the
//!   dashboard can render it.
//!
//! # Bounds, because a size walk is an unbounded operation by default
//!
//! - [`IndexPolicy::forbidden_roots`] refuses `/` and `$HOME` — and any
//!   ancestor of them — before any walk begins. The comparison is made on
//!   RESOLVED paths (`canonicalize`, falling back to a lexical `.`/`..` fold),
//!   so a `..`-laced spelling of a forbidden root is refused exactly like the
//!   direct one.
//! - Symlinks are never followed and never counted, so a link out of a worktree
//!   can neither inflate the figure nor loop.
//! - [`IndexPolicy::max_depth`] caps descent; [`IndexPolicy::walk_budget`] caps
//!   wall time, read between directories AND inside one directory's listing
//!   (#12218). Either bound sets [`DirSize::truncated`] and returns the
//!   partial total rather than failing. A caller with a deadline of its own
//!   tightens the wall-time bound for one call through
//!   [`DirSizeIndex::measure_within`] (#6929); the policy ceiling still applies,
//!   so the per-call budget can only ever shorten the walk.
//! - A directory the OS refuses is recorded in [`DirSize::unreadable`] and the
//!   walk continues. It is never cached, so the next refresh retries it.
//! - Memory is bounded by sealing: a complete subtree of at most
//!   [`IndexPolicy::seal_max_dirs`] directories is kept as ONE node revalidated
//!   on its top directory's mtime, so the map grows with the number of such
//!   subtrees, not with the directory count. A directory a re-read no longer
//!   lists is pruned with its whole subtree at once, so deleted trees never
//!   linger even when every walk is truncated.
//! - [`IndexPolicy::max_entries`] caps the cached directory nodes outright
//!   (#13915). A refresh that leaves more than the cap evicts its own most
//!   recently visited nodes until the index fits; an evicted directory is
//!   re-read on the next refresh, so totals stay exact and only reuse is lost.
//!
//! # Known duplication, for whoever touches either walker next
//!
//! [`sum_entries`]'s per-entry classification (skip symlink, recurse into a
//! directory, add a regular file's length) repeats the inner loop of
//! `trusty_common::sys_metrics`'s private `walk_bounded`. Folding both onto one
//! shared `sys_metrics` primitive is follow-up work that ships inside the next
//! change touching either side, not a standalone cleanup.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// How long a cached ROOT total is served without touching the filesystem.
///
/// Matches the 60-second ticker `dir_size_bytes` already runs on for the
/// daemon's `/health` `disk_bytes`, so the Disk dashboard is no staler than the
/// figure the daemon already publishes.
pub const DEFAULT_MAX_AGE: Duration = Duration::from_secs(60);

/// How long a cached DIRECTORY node is trusted on an unchanged mtime.
///
/// Why: directory mtime does not move when an existing file grows in place, so
/// mtime alone would never notice a log or database file expanding. Fifteen
/// minutes bounds that blind spot while still letting the common case — a tree
/// nobody touched — revalidate at one stat per directory.
pub const DEFAULT_NODE_MAX_AGE: Duration = Duration::from_secs(900);

/// Deepest directory level the walk will open, counting the root as level 0.
///
/// Same value and same reasoning as `dir_size_bytes`'s own cap (#4764): real
/// worktrees nest well under ten levels, so this only trips on something
/// already pathological.
pub const DEFAULT_MAX_DEPTH: usize = 64;

/// Wall-clock CEILING on one refresh.
///
/// A refresh that has run this long is contending with build churn rather than
/// measuring it; the partial total plus [`DirSize::truncated`] is strictly more
/// useful than holding the thread.
///
/// This is a ceiling, not a quota: a caller under its own deadline asks for
/// less through [`DirSizeIndex::measure_within`], and the walk runs under
/// whichever of the two is shorter (#6929).
pub const DEFAULT_WALK_BUDGET: Duration = Duration::from_secs(30);

/// Largest complete subtree, in directories, folded into one sealed node.
///
/// Why: one node per directory cost ~508 B live in the daemon, and a fleet of
/// worktrees holds millions of directories, almost all of them inside small
/// leaf-heavy subtrees (a crate's `incremental/` session, one package under
/// `node_modules/`). Sealing such a subtree keeps one node for it instead of
/// one per directory, so the index grows with the number of those subtrees.
/// What: a sealed node is revalidated on its OWN mtime and the node backstop
/// only. A file or directory created or deleted inside a sealed subtree, below
/// its top directory, therefore shows up only within the 15-minute
/// [`DEFAULT_NODE_MAX_AGE`] re-read bound. That is wider than before sealing,
/// when such a change showed up on the next per-root refresh, within the
/// 60-second [`DEFAULT_MAX_AGE`]. 512 keeps a re-read of a dirty sealed
/// subtree small.
pub const DEFAULT_SEAL_MAX_DIRS: usize = 512;

/// Most directory nodes one index keeps cached between refreshes.
///
/// Why (#13915): sealing slows the index's growth but does not stop it — it
/// still grows with the number of sealed subtrees, about 11.5 MB per 100k
/// directories on the 1M-directory record. A fixed cap is the only bound that
/// holds for any fleet size.
/// What: 200,000 nodes. At the ~508 B one node cost before names-only
/// children, that is under ~100 MB, a hard ceiling; the daemon reads its own
/// value from `disk.size_index_max_entries`. A fleet that needs more than the
/// cap still gets exact totals, at the cost of re-reading the evicted part.
/// Test: `a_walk_over_a_tree_larger_than_the_cap_leaves_the_index_at_the_cap`.
pub const DEFAULT_MAX_ENTRIES: usize = 200_000;

/// Directories opened between two clock reads during a refresh.
const BUDGET_CHECK_INTERVAL: usize = 256;

/// Below this budget the refresh reads the clock at EVERY directory.
///
/// Why: 256 directories is a cheap sampling interval against a 30-second
/// ceiling and a useless one against the sub-second budget a nearly-spent
/// survey deadline hands down — the walk would overshoot by however long those
/// 256 `read_dir` calls take (#6929). A caller that asked for 200 ms must get
/// an answer in about 200 ms, so under a second the walk pays for one
/// `Instant::now` per directory, which is nanoseconds against a syscall.
const CLOCK_EVERY_DIRECTORY_BELOW: Duration = Duration::from_secs(1);

/// Entries listed inside ONE directory between two clock reads.
///
/// Why (#12218): the per-directory check alone cannot stop a walk that is
/// inside one huge directory — a shared `target/debug/deps` held 584,263
/// entries, and `tm doctor`'s 2-second size budget ran for over 70 seconds.
/// 64 entry stats cost well under a millisecond, so this is the overshoot.
const ENTRY_CHECK_INTERVAL: usize = 64;

/// The bounds and cadences one [`DirSizeIndex`] runs under.
///
/// Why: every field here is a bound on an operation that is unbounded by
/// default, so they are stated in one place a caller can read and a test can
/// pin rather than scattered as constants inside the walk.
/// What: the two staleness windows, the two walk bounds, and the root
/// allowlist's inverse.
/// Test: `default_policy_forbids_the_filesystem_root`,
/// `a_forbidden_root_is_refused_before_any_walk`.
#[derive(Debug, Clone)]
pub struct IndexPolicy {
    /// Serve a cached root total younger than this with no syscalls at all.
    pub max_age: Duration,
    /// Re-read a directory older than this even when its mtime is unchanged.
    pub node_max_age: Duration,
    /// Deepest level to open, root counted as 0.
    pub max_depth: usize,
    /// Wall-clock ceiling on one refresh.
    ///
    /// A ceiling, never a floor: [`DirSizeIndex::measure_within`] takes the
    /// shorter of this and the caller's own remaining budget (#6929).
    pub walk_budget: Duration,
    /// Paths that may never be indexed, nor may any ancestor of them be.
    pub forbidden_roots: Vec<PathBuf>,
    /// Seal a complete subtree of at most this many directories into one node;
    /// `0` keeps one node per directory. See [`DEFAULT_SEAL_MAX_DIRS`].
    pub seal_max_dirs: usize,
    /// Most directory nodes kept after a refresh; `0` caches none. See
    /// [`DEFAULT_MAX_ENTRIES`].
    pub max_entries: usize,
}

impl Default for IndexPolicy {
    fn default() -> Self {
        Self {
            max_age: DEFAULT_MAX_AGE,
            node_max_age: DEFAULT_NODE_MAX_AGE,
            max_depth: DEFAULT_MAX_DEPTH,
            walk_budget: DEFAULT_WALK_BUDGET,
            forbidden_roots: default_forbidden_roots(),
            seal_max_dirs: DEFAULT_SEAL_MAX_DIRS,
            max_entries: DEFAULT_MAX_ENTRIES,
        }
    }
}

/// The roots no default-configured index will ever walk.
///
/// Why: "measure this directory" pointed at `/` or `$HOME` is a whole-machine
/// sweep. Refusing both by default means a caller has to opt in explicitly to
/// ask for one, rather than reaching it through a mistake.
/// What: the filesystem root, plus `$HOME` when the environment names one.
/// Test: `default_policy_forbids_the_filesystem_root`.
fn default_forbidden_roots() -> Vec<PathBuf> {
    let mut roots = vec![PathBuf::from("/")];
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if !home.as_os_str().is_empty() {
            roots.push(home);
        }
    }
    roots
}

/// Why a measurement could not even be attempted.
///
/// Why: these two are refusals, not failures — the index declined to walk. A
/// walk that STARTS and hits a bound or an unreadable subtree returns a partial
/// [`DirSize`] instead, because a partial disk figure is still a disk figure.
/// Test: `a_forbidden_root_is_refused_before_any_walk`,
/// `a_file_path_is_not_a_directory`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SizeIndexError {
    /// The path is a forbidden root, or an ancestor of one.
    #[error(
        "refusing to index `{path}`: it is, or contains, a root this index never walks by default"
    )]
    ForbiddenRoot {
        /// The path as the caller supplied it.
        path: PathBuf,
    },
    /// The path is missing, or is not a directory (a symlink included).
    #[error("refusing to index `{path}`: not a directory")]
    NotADirectory {
        /// The path as the caller supplied it.
        path: PathBuf,
    },
}

/// One measured directory total, with everything needed to judge it.
///
/// Why: DOC-73 §16.5's `generated_at` exists because a cached figure must
/// disclose its own age, and §16.1 notes the existing primitives silently
/// return partial totals. This struct carries the age AND the two ways the
/// number can be short, so no caller has to guess. Both shortfalls ride on the
/// cached record as well, so a cache hit never launders a partial figure into a
/// clean one.
/// Test: `a_second_read_inside_the_cadence_performs_no_walk`,
/// `an_unreadable_subtree_is_recorded_not_fatal`,
/// `a_cached_read_still_reports_truncation`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DirSize {
    /// The root that was measured, exactly as the caller supplied it.
    pub path: PathBuf,
    /// Sum of regular-file lengths beneath `path`, symlinks excluded.
    pub bytes: u64,
    /// When the walk behind this figure ran. Not "now" for a cached hit.
    pub measured_at: SystemTime,
    /// A depth cap or the wall-clock budget cut the walk short.
    pub truncated: bool,
    /// Directories the OS refused, whose contents are therefore uncounted.
    pub unreadable: Vec<PathBuf>,
    /// This figure was served from cache without touching the filesystem.
    pub from_cache: bool,
}

/// Cumulative counters, and the only way to prove the cache is a cache.
///
/// Why: "does not re-walk" is not observable from a byte total — the same
/// number comes back either way. These counters are what
/// `a_second_read_inside_the_cadence_performs_no_walk` asserts on, and what
/// makes the incremental claim testable rather than asserted.
/// What: `directories_read` counts `read_dir` calls, `directories_revalidated`
/// counts directories whose cached listing was reused after an mtime check,
/// `cache_hits` counts measurements answered with no syscall at all.
/// Test: `a_second_read_inside_the_cadence_performs_no_walk`,
/// `a_changed_subtree_is_the_only_one_re_read`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexStats {
    /// Directories whose entries were listed with `read_dir`.
    pub directories_read: u64,
    /// Directories reused on an unchanged mtime, costing one stat.
    pub directories_revalidated: u64,
    /// Measurements answered from the root cache, costing nothing.
    pub cache_hits: u64,
    /// Measurements that ran a refresh walk.
    pub refreshes: u64,
}

/// One cached directory: what it holds directly, and what hangs off it.
///
/// A SEALED node (`sealed_dirs > 0`) stands for its whole subtree: `own_bytes`
/// is the subtree total, `children` is empty, and `read_at` is the oldest read
/// inside it, so the backstop still fires on the stalest part.
///
/// A child is stored as its NAME, not a second copy of its full path: the full
/// path lives once, as the node's key in `DirSizeIndex::nodes`, and a child's
/// path is that key joined with the name.
/// Test: `a_child_is_held_as_its_name_not_a_second_full_path`.
#[derive(Debug)]
struct DirNode {
    /// Directory mtime when its entries were last listed.
    mtime: Option<SystemTime>,
    /// Sum of the direct regular-file lengths in this directory, or of the
    /// whole subtree when sealed.
    own_bytes: u64,
    /// Immediate child directory names. Empty when sealed.
    // #13915: a name, not a second full path, per child.
    children: Vec<Box<OsStr>>,
    /// When `read_dir` last ran here — the [`IndexPolicy::node_max_age`] clock.
    read_at: Instant,
    /// Directories this sealed node stands for; `0` for an open node.
    sealed_dirs: u32,
}

/// One directory's folded subtree, as [`DirSizeIndex::fold_and_seal`] sees it.
#[derive(Debug, Clone, Copy)]
struct Folded {
    bytes: u64,
    dirs: usize,
    /// Every directory below was listed whole: no cut, cap, refusal or skip.
    complete: bool,
    oldest: Instant,
}

/// One cached root total.
#[derive(Debug)]
struct RootRecord {
    bytes: u64,
    measured_at: SystemTime,
    read_at: Instant,
    truncated: bool,
    unreadable: Vec<PathBuf>,
    /// Whether the WALK BUDGET, rather than the depth cap, cut this walk short.
    ///
    /// Why the two are told apart even though both set
    /// [`DirSize::truncated`]: a depth-capped total is deterministic — the same
    /// tree measured again returns the same number — so caching it is right. A
    /// budget-exhausted total is whatever fraction the clock allowed, so
    /// caching it would serve an arbitrary slice of the tree as the root total
    /// for a whole [`IndexPolicy::max_age`] window, to readers that arrived
    /// with a full budget included (#6929).
    budget_exhausted: bool,
}

/// A path → bytes-with-timestamp cache whose refresh is incremental.
///
/// Why: see the module docs — a TiB-scale sunburst cannot walk cold on every
/// load, and DOC-73 §16.6 item 1 makes this the prerequisite for the rest of
/// the Disk work.
/// What: [`measure`](Self::measure) is the whole surface. Inside
/// [`IndexPolicy::max_age`] it answers from the root cache with no syscalls;
/// outside it, it re-reads only the directories whose mtime moved, reusing
/// every other cached node at one stat apiece.
///
/// Not `Sync`-shared: hold it behind the caller's own lock. Nothing here spawns
/// or blocks on anything, so a `Mutex` around it is enough.
/// Test: `size_index_tests`.
#[derive(Debug)]
pub struct DirSizeIndex {
    policy: IndexPolicy,
    /// Keyed by a shared path, so a refresh's own bookkeeping (stack, visit
    /// order, seen-set) clones the key's allocation instead of copying it.
    // #13915: one shared path allocation per directory.
    nodes: HashMap<Arc<Path>, DirNode>,
    roots: HashMap<PathBuf, RootRecord>,
    stats: IndexStats,
}

impl Default for DirSizeIndex {
    fn default() -> Self {
        Self::with_policy(IndexPolicy::default())
    }
}

impl DirSizeIndex {
    /// An empty index under [`IndexPolicy::default`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty index under an explicit policy.
    ///
    /// The forbidden roots are resolved here, once, so every later
    /// [`guard_root`](Self::guard_root) comparison has both sides in the same
    /// form without re-resolving a fixed list on every call. The policy this
    /// index reports through [`policy`](Self::policy) therefore holds the
    /// RESOLVED roots, not the spellings the caller passed.
    /// Test: `a_forbidden_root_is_refused_before_any_walk`,
    /// `a_dot_dot_path_into_a_forbidden_root_is_refused`.
    #[must_use]
    pub fn with_policy(mut policy: IndexPolicy) -> Self {
        policy.forbidden_roots = policy
            .forbidden_roots
            .iter()
            .map(|root| resolve_for_guard(root))
            .collect();
        Self {
            policy,
            nodes: HashMap::new(),
            roots: HashMap::new(),
            stats: IndexStats::default(),
        }
    }

    /// The counters. See [`IndexStats`] for why they exist.
    #[must_use]
    pub fn stats(&self) -> IndexStats {
        self.stats
    }

    /// The bounds this index runs under.
    #[must_use]
    pub fn policy(&self) -> &IndexPolicy {
        &self.policy
    }

    /// Drop every cached fact about `root` and everything under it.
    ///
    /// Why: the Disk dashboard's clear action (§16.4) deletes a worktree, and a
    /// cached total for a path that no longer exists would survive for a whole
    /// `max_age` window afterwards.
    /// Test: `invalidate_forces_the_next_read_to_walk`.
    pub fn invalidate(&mut self, root: &Path) {
        self.roots.remove(root);
        self.nodes.retain(|path, _| !path.starts_with(root));
    }

    /// Bytes under `root`, from cache when fresh and from an incremental
    /// refresh when not.
    ///
    /// Why: this is the one entry point, so the cache can never be bypassed by
    /// accident — there is no uncached spelling to reach for.
    /// What: refuses a forbidden or non-directory root outright; otherwise
    /// serves a root record younger than [`IndexPolicy::max_age`] with no
    /// syscalls, or walks, reusing every directory whose mtime is unchanged and
    /// young enough. Bounds and unreadable subtrees surface on the returned
    /// [`DirSize`] rather than as errors.
    ///
    /// # Errors
    ///
    /// [`SizeIndexError::ForbiddenRoot`] when `root` is, or contains, a
    /// forbidden root; [`SizeIndexError::NotADirectory`] when it is missing or
    /// is not a directory. Both are decided before any walk begins.
    ///
    /// Test: `a_second_read_inside_the_cadence_performs_no_walk`,
    /// `a_changed_subtree_is_the_only_one_re_read`,
    /// `bytes_sum_the_files_in_a_known_tree`,
    /// `a_forbidden_root_is_refused_before_any_walk`.
    pub fn measure(&mut self, root: &Path) -> Result<DirSize, SizeIndexError> {
        self.measure_within(root, None)
    }

    /// [`measure`](Self::measure), under at most `budget` of wall clock.
    ///
    /// Why: [`measure`](Self::measure) alone can only promise the index's own
    /// [`IndexPolicy::walk_budget`], so a caller under a deadline of its own had
    /// no way to bound one walk. The Disk survey is that caller: a cold refresh
    /// starting at 24 seconds into a 30-second survey ran its full 30-second
    /// ceiling, and the console's stdio transport cut the call off at 30 with no
    /// survey at all (#6929).
    /// What: the walk runs for the SHORTER of `budget` and the policy ceiling,
    /// so this can only ever tighten the bound, never loosen it. `None` means
    /// the caller has no deadline and the policy ceiling stands. A walk the
    /// budget stops returns the partial total with [`DirSize::truncated`] set —
    /// it never blocks and never fails — and that partial is NOT installed as
    /// the cached root total; see [`RootRecord::budget_exhausted`].
    ///
    /// # Errors
    ///
    /// The same two refusals [`measure`](Self::measure) documents, both decided
    /// before any walk begins.
    ///
    /// Test: `a_caller_budget_bounds_the_walk_below_the_policy_ceiling`,
    /// `the_policy_ceiling_still_caps_a_generous_caller_budget`,
    /// `a_budget_exhausted_partial_is_never_cached_as_the_root_total`.
    pub fn measure_within(
        &mut self,
        root: &Path,
        budget: Option<Duration>,
    ) -> Result<DirSize, SizeIndexError> {
        if let Err(refusal) = self.guard_root(root) {
            // A root that is gone takes its cached subtree with it, or a
            // deleted worktree's nodes would outlive it.
            if matches!(refusal, SizeIndexError::NotADirectory { .. }) {
                self.roots.remove(root);
                self.prune_subtree(root);
            }
            return Err(refusal);
        }
        let root = root.to_path_buf();

        if let Some(record) = self.roots.get(&root)
            && record.read_at.elapsed() < self.policy.max_age
        {
            self.stats.cache_hits += 1;
            return Ok(record.to_dir_size(root, true));
        }

        let ceiling = self.policy.walk_budget;
        let record = self.refresh(&root, budget.map_or(ceiling, |asked| asked.min(ceiling)));
        let size = record.to_dir_size(root.clone(), false);
        if !record.budget_exhausted {
            self.roots.insert(root, record);
        }
        Ok(size)
    }

    /// Reject `root` before any syscall runs.
    ///
    /// What: a forbidden root is matched in the containing direction — a
    /// candidate that is an ANCESTOR of `$HOME` (`/Users`) is refused too,
    /// because walking it walks `$HOME`.
    ///
    /// Both sides of that comparison are resolved first. `Path::starts_with` is
    /// purely lexical, so an unresolved `$HOME/x/../..` compares as unrelated to
    /// `$HOME` while naming its parent — the guard would pass and the walk would
    /// start above the root it was told to refuse. Candidate and forbidden roots
    /// therefore both go through [`resolve_for_guard`], and the forbidden set is
    /// resolved once in [`DirSizeIndex::with_policy`] rather than per call.
    ///
    /// Directory-ness is checked FIRST, on the LITERAL path, so a symlinked root
    /// is refused as [`SizeIndexError::NotADirectory`] rather than resolved into
    /// its target; "symlinks are never followed" then holds without a root
    /// exception, even though the guard's own comparison resolves them.
    /// Test: `a_dot_dot_path_into_a_forbidden_root_is_refused`,
    /// `a_forbidden_root_is_refused_before_any_walk`,
    /// `a_file_path_is_not_a_directory`.
    fn guard_root(&self, root: &Path) -> Result<(), SizeIndexError> {
        let is_dir = std::fs::symlink_metadata(root).is_ok_and(|md| md.is_dir());
        if !is_dir {
            return Err(SizeIndexError::NotADirectory {
                path: root.to_path_buf(),
            });
        }
        // #6926: compare resolved forms — a `..`-laced spelling of a forbidden
        // root is the same directory and must be refused the same way.
        let resolved = resolve_for_guard(root);
        if self
            .policy
            .forbidden_roots
            .iter()
            .any(|forbidden| forbidden.starts_with(&resolved))
        {
            return Err(SizeIndexError::ForbiddenRoot {
                path: root.to_path_buf(),
            });
        }
        Ok(())
    }

    /// One incremental refresh of the subtree at `root`.
    ///
    /// What: an explicit stack, holding at most one `ReadDir` at a time (the
    /// #4764 discipline `dir_size_bytes` documents — a directory handle is
    /// drained and dropped before any child is opened). Each popped directory
    /// is either revalidated (mtime matches a young cached node: reuse its
    /// bytes and children, one stat) or re-read (`read_dir`). Totals are then
    /// summed bottom-up over the visit order, which is a DFS pre-order, so
    /// reversing it guarantees every child is folded in before its parent.
    /// `budget` is already the tighter of the caller's and the policy's — see
    /// [`measure_within`](Self::measure_within), which is the only caller.
    /// The budget also binds INSIDE one directory's listing: a listing the
    /// deadline cuts contributes what it counted and is stored with no mtime,
    /// so [`can_reuse`](Self::can_reuse) never serves it as complete.
    /// Test: `a_changed_subtree_is_the_only_one_re_read`,
    /// `a_deleted_subtree_drops_out_of_the_total`,
    /// `a_caller_budget_bounds_the_walk_below_the_policy_ceiling`,
    /// `the_budget_binds_inside_one_large_directory`.
    fn refresh(&mut self, root: &Path, budget: Duration) -> RootRecord {
        self.stats.refreshes += 1;
        let started = Instant::now();
        let deadline = started.checked_add(budget);
        let mut truncated = false;
        let mut budget_exhausted = false;
        let mut unreadable: Vec<PathBuf> = Vec::new();
        // One allocation per directory, shared by the stack, the visit order,
        // the seen-set and the node key.
        let mut visited: Vec<Arc<Path>> = Vec::new();
        let mut seen: HashSet<Arc<Path>> = HashSet::new();
        let mut stack: Vec<(Arc<Path>, usize)> = vec![(self.shared_path(root), 0)];
        let mut scratch = PathBuf::new();
        let mut opened = 0usize;
        let check_every = if budget < CLOCK_EVERY_DIRECTORY_BELOW {
            1
        } else {
            BUDGET_CHECK_INTERVAL
        };

        while let Some((dir, depth)) = stack.pop() {
            opened += 1;
            if opened.is_multiple_of(check_every) && started.elapsed() >= budget {
                truncated = true;
                budget_exhausted = true;
                break;
            }
            if !seen.insert(Arc::clone(&dir)) {
                continue;
            }
            visited.push(Arc::clone(&dir));

            let mtime = std::fs::symlink_metadata(&dir)
                .ok()
                .and_then(|md| md.modified().ok());

            if self.can_reuse(&dir, mtime) {
                self.stats.directories_revalidated += 1;
                truncated |= self.push_children_of(&dir, depth, &mut stack, &mut scratch);
                continue;
            }

            let Ok(entries) = std::fs::read_dir(&dir) else {
                // #6926: a refused subtree is disclosed, never fatal, and never
                // cached — the next refresh retries it.
                unreadable.push(dir.to_path_buf());
                self.prune_subtree(&dir);
                continue;
            };
            self.stats.directories_read += 1;
            let listing = sum_entries(entries, deadline);
            // #13915: a cut listing keeps the cached children it did not reach
            // linked, so a later prune can still find their subtrees.
            let children = if listing.cut {
                self.keep_unreached_children(&dir, listing.children)
            } else {
                listing.children
            };
            let previous = self.nodes.insert(
                Arc::clone(&dir),
                DirNode {
                    // #12218: a cut listing keeps no mtime, so it is re-read
                    // next time rather than reused as this directory's whole.
                    mtime: if listing.cut { None } else { mtime },
                    own_bytes: listing.own_bytes,
                    children,
                    read_at: Instant::now(),
                    sealed_dirs: 0,
                },
            );
            // A child the fresh listing no longer names is gone: drop its
            // subtree now, whether or not this walk completes. A cut listing
            // proves nothing about the children it did not reach.
            if let Some(previous) = previous
                && !listing.cut
            {
                self.prune_dropped_children(&dir, previous.children);
            }
            if listing.cut {
                truncated = true;
                budget_exhausted = true;
                break;
            }
            truncated |= self.push_children_of(&dir, depth, &mut stack, &mut scratch);
        }

        // Deleted subtrees were already pruned where their parent was re-read,
        // so there is no whole-map sweep here: it cost O(every node) per root
        // and never ran at all on a truncated walk, which on a large fleet is
        // every walk.
        let bytes = self.fold_and_seal(&visited, root);
        self.trim_to_cap(&visited);
        RootRecord {
            bytes,
            measured_at: SystemTime::now(),
            read_at: Instant::now(),
            truncated,
            unreadable,
            budget_exhausted,
        }
    }

    /// Whether `dir`'s cached listing may be reused on this refresh.
    ///
    /// What: both clocks must agree — the mtime must be known and unchanged
    /// (nothing was created, deleted, or renamed in this directory) AND the
    /// node must be younger than [`IndexPolicy::node_max_age`] (the backstop
    /// for a file that grew in place, which moves no directory mtime).
    /// Test: `the_node_backstop_re_reads_a_file_that_grew_in_place`,
    /// `the_node_backstop_bound_is_exact` (both sides of `node_max_age`).
    fn can_reuse(&self, dir: &Path, mtime: Option<SystemTime>) -> bool {
        self.nodes.get(dir).is_some_and(|node| {
            node.mtime.is_some()
                && node.mtime == mtime
                && node.read_at.elapsed() < self.policy.node_max_age
        })
    }

    /// Queue `dir`'s cached children, unless the depth cap stops us.
    ///
    /// Each child path is `dir` joined with the stored name, built in
    /// `scratch` and shared with an existing node key when there is one.
    /// Returns whether the cap truncated the walk here.
    fn push_children_of(
        &self,
        dir: &Path,
        depth: usize,
        stack: &mut Vec<(Arc<Path>, usize)>,
        scratch: &mut PathBuf,
    ) -> bool {
        let Some(node) = self.nodes.get(dir) else {
            return false;
        };
        if depth >= self.policy.max_depth {
            return !node.children.is_empty();
        }
        for name in &node.children {
            join_into(scratch, dir, name);
            stack.push((self.shared_path(scratch), depth + 1));
        }
        false
    }

    /// `path` as a shared allocation: the existing node key's, or a new one.
    /// Test: `a_child_is_held_as_its_name_not_a_second_full_path`.
    fn shared_path(&self, path: &Path) -> Arc<Path> {
        self.nodes
            .get_key_value(path)
            .map_or_else(|| Arc::from(path), |(key, _)| Arc::clone(key))
    }

    /// Sum subtree totals bottom-up, seal small complete subtrees, and return
    /// the root's total.
    ///
    /// Why: the totals pass already sees every visited subtree's size and
    /// completeness, so sealing costs no second walk.
    /// What: `visited` is DFS pre-order, so a parent always precedes its
    /// children; walking it in reverse therefore has every child's subtotal in
    /// hand before its parent is folded. A directory with no node (one the OS
    /// refused) contributes zero, which is what [`DirSize::unreadable`]
    /// discloses. An open node whose subtree is complete and holds at most
    /// [`IndexPolicy::seal_max_dirs`] directories is then sealed, outermost
    /// first; the total is unchanged by sealing.
    /// Test: `sealing_keeps_the_total_and_shrinks_the_index`,
    /// `an_incomplete_subtree_is_never_sealed`.
    fn fold_and_seal(&mut self, visited: &[Arc<Path>], root: &Path) -> u64 {
        let limit = self.policy.seal_max_dirs;
        let mut folded: HashMap<&Path, Folded> = HashMap::with_capacity(visited.len());
        let mut to_seal: Vec<(&Path, Folded)> = Vec::new();
        let mut scratch = PathBuf::new();
        let now = Instant::now();
        for path in visited.iter().rev() {
            let path: &Path = path;
            let entry = match self.nodes.get(path) {
                None => Folded {
                    bytes: 0,
                    dirs: 1,
                    complete: false,
                    oldest: now,
                },
                Some(node) if node.sealed_dirs > 0 => Folded {
                    bytes: node.own_bytes,
                    dirs: node.sealed_dirs as usize,
                    complete: node.mtime.is_some(),
                    oldest: node.read_at,
                },
                Some(node) => {
                    let mut entry = Folded {
                        bytes: node.own_bytes,
                        dirs: 1,
                        complete: node.mtime.is_some(),
                        oldest: node.read_at,
                    };
                    for name in &node.children {
                        join_into(&mut scratch, path, name);
                        let Some(sub) = folded.get(scratch.as_path()) else {
                            entry.complete = false;
                            continue;
                        };
                        entry.bytes = entry.bytes.saturating_add(sub.bytes);
                        entry.dirs = entry.dirs.saturating_add(sub.dirs);
                        entry.complete &= sub.complete;
                        entry.oldest = entry.oldest.min(sub.oldest);
                    }
                    if entry.complete && !node.children.is_empty() && entry.dirs <= limit {
                        to_seal.push((path, entry));
                    }
                    entry
                }
            };
            folded.insert(path, entry);
        }
        let total = folded.get(root).map_or(0, |entry| entry.bytes);
        // Outermost first: sealing a parent prunes the inner candidates, which
        // then find no node and are skipped.
        for (path, entry) in to_seal.into_iter().rev() {
            self.seal(path, entry);
        }
        total
    }

    /// Fold `dir`'s subtree into its own node and drop every node below it.
    // #13915: seal complete small subtrees so the index stays memory-bounded.
    fn seal(&mut self, dir: &Path, entry: Folded) {
        let Ok(sealed_dirs) = u32::try_from(entry.dirs) else {
            return;
        };
        let Some(node) = self.nodes.get_mut(dir) else {
            return;
        };
        let children = std::mem::take(&mut node.children);
        node.own_bytes = entry.bytes;
        node.read_at = entry.oldest;
        node.sealed_dirs = sealed_dirs;
        for name in children {
            self.prune_subtree(&dir.join(&*name));
        }
    }

    /// Evict this refresh's nodes, last visited first, until the index holds
    /// at most [`IndexPolicy::max_entries`] nodes.
    ///
    /// Why: the cap must hold after every walk, whatever the tree's size, and
    /// eviction must leave no orphan a later prune could not reach.
    /// What: `visited` is DFS pre-order, so every node's descendants come after
    /// it; evicting from the tail removes a suffix, and the nodes kept are a
    /// prefix whose parents are kept too. [`prune_subtree`](Self::prune_subtree)
    /// also takes any cached child the walk did not reach. An evicted directory
    /// has no node, so the next refresh re-reads it: the total stays exact.
    /// The index was at or under the cap before this refresh, so evicting this
    /// refresh's nodes is always enough.
    /// Test: `a_walk_over_a_tree_larger_than_the_cap_leaves_the_index_at_the_cap`,
    /// `a_capped_index_keeps_no_entry_its_parent_does_not_link`.
    // #13915: a configured entry cap, so the index is bounded for any fleet.
    fn trim_to_cap(&mut self, visited: &[Arc<Path>]) {
        for dir in visited.iter().rev() {
            if self.nodes.len() <= self.policy.max_entries {
                break;
            }
            self.prune_subtree(dir);
        }
        debug_assert!(
            self.nodes.len() <= self.policy.max_entries,
            "the entry cap must hold after a refresh"
        );
    }

    /// `reached` plus every child `dir`'s cached node links that `reached`
    /// lacks.
    ///
    /// Why: a cut listing proves nothing about the children it did not reach.
    /// Dropping them from `dir`'s node unlinked their cached subtrees, so
    /// [`prune_subtree`](Self::prune_subtree) could never remove them after a
    /// deletion and they stayed for the daemon's lifetime.
    /// What: the walk stops at the cut, so a kept child is never visited; it
    /// folds in as zero and marks `dir` incomplete, which leaves the total and
    /// sealing as they were. The next whole listing prunes what is gone.
    /// Test: `a_cut_re_read_keeps_unreached_children_reachable_for_pruning`.
    // #13915: keep unreached children linked so deleted subtrees stay prunable.
    fn keep_unreached_children(&self, dir: &Path, mut reached: Vec<Box<OsStr>>) -> Vec<Box<OsStr>> {
        let Some(node) = self.nodes.get(dir) else {
            return reached;
        };
        let seen: HashSet<&OsStr> = reached.iter().map(|name| &**name).collect();
        let missing: Vec<Box<OsStr>> = node
            .children
            .iter()
            .filter(|name| !seen.contains(&***name))
            .cloned()
            .collect();
        reached.extend(missing);
        reached.shrink_to_fit();
        reached
    }

    /// Drop the subtrees of `previous` children that `dir`'s node no longer
    /// lists.
    // #13915: prune orphaned subtrees so deleted trees never linger in the index.
    fn prune_dropped_children(&mut self, dir: &Path, previous: Vec<Box<OsStr>>) {
        if previous.is_empty() {
            return;
        }
        let dropped: Vec<Box<OsStr>> = {
            let kept: HashSet<&OsStr> = self
                .nodes
                .get(dir)
                .map(|node| node.children.iter().map(|name| &**name).collect())
                .unwrap_or_default();
            previous
                .into_iter()
                .filter(|name| !kept.contains(&**name))
                .collect()
        };
        for name in dropped {
            self.prune_subtree(&dir.join(&*name));
        }
    }

    /// Remove `dir`'s node and every node reachable below it.
    ///
    /// Why: deleted directories were only swept by a COMPLETE walk, and on a
    /// large fleet the budget cuts every walk, so their nodes stayed forever.
    /// What: follows the cached `children` links, so it costs the size of the
    /// removed subtree rather than of the whole map.
    /// Test: `a_deleted_subtree_is_pruned_even_when_the_walk_is_truncated`,
    /// `a_vanished_root_drops_its_cached_subtree`.
    fn prune_subtree(&mut self, dir: &Path) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(path) = stack.pop() {
            if let Some(node) = self.nodes.remove(path.as_path()) {
                stack.extend(node.children.iter().map(|name| path.join(&**name)));
            }
        }
    }
}

impl RootRecord {
    fn to_dir_size(&self, path: PathBuf, from_cache: bool) -> DirSize {
        DirSize {
            path,
            bytes: self.bytes,
            measured_at: self.measured_at,
            truncated: self.truncated,
            unreadable: self.unreadable.clone(),
            from_cache,
        }
    }
}

/// The form the forbidden-root comparison is made in.
///
/// Why (#6926): `Path::starts_with` compares components literally, so
/// `$HOME/x/../..` reads as unrelated to `$HOME` while naming its parent. A
/// guard that compares raw spellings therefore lets a `..`-laced path walk the
/// exact tree it was configured to refuse. Both the candidate and the forbidden
/// list are resolved through here so the comparison is between directories, not
/// between strings.
/// What: `canonicalize` where it succeeds — it resolves `.`, `..`, and symlinked
/// ancestors, which is strictly the stronger guard. When it cannot (a missing or
/// unreadable ancestor), falls back to [`lexical_normalize`], which resolves
/// `.` and `..` without touching the filesystem. The fallback is weaker against
/// a symlinked ancestor; it is a floor, not the intended path.
/// Test: `a_dot_dot_path_into_a_forbidden_root_is_refused`.
fn resolve_for_guard(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| lexical_normalize(path))
}

/// Resolve `.` and `..` textually, without a syscall.
///
/// Why: [`resolve_for_guard`] cannot leave a path unresolved when
/// `canonicalize` fails — an unresolved `..` is exactly the traversal the guard
/// exists to catch. This is the floor it falls back to, so it has to fold `..`
/// on its own rather than returning the path untouched.
/// What: `..` pops the previous component, `.` is dropped, everything else is
/// kept. Popping past the root is a no-op, so `/a/../..` is `/` rather than an
/// empty path or an error. A leading `..` on a RELATIVE path pops nothing and is
/// discarded, which is one reason this is only the fallback — every root the
/// guard sees in practice is absolute, and `canonicalize` handles the rest.
/// Test: `lexical_normalize_folds_dot_and_dot_dot`.
fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Write `dir` joined with the single-component `name` into `out`, reusing its
/// buffer — the same path `DirEntry::path` builds, without a fresh allocation.
/// Test: `a_child_is_held_as_its_name_not_a_second_full_path`.
fn join_into(out: &mut PathBuf, dir: &Path, name: &OsStr) {
    out.clear();
    out.push(dir);
    out.push(name);
}

/// What one directory's listing found, and whether the deadline cut it.
struct Listing {
    /// Sum of the direct regular-file lengths counted.
    own_bytes: u64,
    /// Child directory names counted.
    children: Vec<Box<OsStr>>,
    /// The deadline stopped the listing, so both fields are a lower bound.
    cut: bool,
}

/// One directory's direct file bytes and its child directories.
///
/// What: entry types come from `DirEntry::file_type`, which does not traverse a
/// symlink, and a symlink is skipped outright — neither counted as a file nor
/// descended into as a directory. That is what keeps a link pointing out of a
/// worktree from inflating the figure or looping. The clock is read every
/// [`ENTRY_CHECK_INTERVAL`] entries; past `deadline` the listing stops and
/// reports [`Listing::cut`]. `None` means no deadline.
/// Test: `a_symlink_is_neither_followed_nor_counted`,
/// `the_budget_binds_inside_one_large_directory`.
fn sum_entries(entries: std::fs::ReadDir, deadline: Option<Instant>) -> Listing {
    let mut own_bytes = 0u64;
    let mut children = Vec::new();
    for (seen, entry) in entries.flatten().enumerate() {
        // #12218: bound the walk inside one directory, not only between two.
        if let Some(deadline) = deadline
            && seen.is_multiple_of(ENTRY_CHECK_INTERVAL)
            && Instant::now() >= deadline
        {
            children.shrink_to_fit();
            return Listing {
                own_bytes,
                children,
                cut: true,
            };
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        if file_type.is_dir() {
            children.push(entry.file_name().into_boxed_os_str());
        } else if file_type.is_file()
            && let Ok(md) = entry.metadata()
        {
            own_bytes = own_bytes.saturating_add(md.len());
        }
    }
    children.shrink_to_fit();
    Listing {
        own_bytes,
        children,
        cut: false,
    }
}

#[cfg(test)]
#[path = "size_index_tests.rs"]
mod size_index_tests;
