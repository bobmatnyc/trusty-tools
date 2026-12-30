//! Auto-`git init` when `tm` is invoked in a directory that is not a git
//! repository (#6274).
//!
//! Why: `tm` used to stop at the front door of a plain directory. Bare `tm`
//! printed [`super::misc::NON_GIT_FALLBACK_HINT`] ("not in a git project") and
//! did nothing; `tm launch` failed with "no git origin remote found". The
//! operator's next move was always the same — run `git init`, re-run `tm`. This
//! module takes that step for them and then lets the ordinary flow continue
//! exactly as it does for a git repository with no origin remote — which since
//! #6276 means a working session in that checkout, not a second refusal (see
//! [`super::origin_plan`]).
//! What: [`ensure_git_repo`] probes for an existing repository, applies the
//! sanity guards, runs `git init`, and prints a one-line notice. The decision
//! is the pure [`plan_auto_init`]; the "is there a repository here" stderr
//! discrimination is the pure [`stderr_means_no_repository`]. Nothing here
//! installs the `git` executable — a missing `git` is a prerequisite error.
//! #7749: the upward probe is not enough. A directory with a repository BENEATH
//! it is a workspace parent, and a `.git` written here becomes an ancestor
//! repository for every project under it, so the guards also run the downward
//! [`trusty_mpm::core::child_repo_scan::scan_for_child_repo_within`] — the same
//! scan and budget the `CLAUDE.md` seed guard uses (#10461) — and refuse on a child repository or on a
//! scan that could not finish.
//! #9495: git's "no repository" wording is corroborated by an ancestor-`.git`
//! witness before it counts as absence; see [`classify_rev_parse_failure`].
//! #14431: git uses that wording for a bare repository it cannot read, too.
//! There nothing is initialized, and the start is refused when an owner policy
//! could be missed; see [`repo_context`].
//! Test: `auto_git_init_tests.rs`.

use std::path::{Path, PathBuf};

use trusty_mpm::core::child_repo_scan::{
    ChildRepoScan, PROJECT_SCAN_BUDGET, ScanIncomplete, scan_for_child_repo_within,
};
use trusty_mpm::core::{harness_root::read_bare_repository, launch_policy::refuse_unknown_owner};

/// The git executable this module drives.
const GIT_PROGRAM: &str = "git";

/// The stderr prefix that means git found no repository at or above a
/// directory.
///
/// Why: the SHORT phrase `not a git repository` is ambiguous in this codebase —
/// git answers `fatal: not a git repository: (null)` for a STALE WORKTREE
/// POINTER, which is a broken repository rather than no repository at all. The
/// opening parenthesis is what separates the two. Anything else that fails is
/// reported, never auto-initialized.
/// What: covers both wordings of git's upward-discovery failure —
/// `(or any of the parent directories)` and `(or any parent up to mount point
/// <dir>)` — and neither colon form. The same prefix `untracked_sync` matches.
/// Test: `no_repo_stderr_matches_the_long_phrase`,
/// `classify_accepts_the_mount_boundary_wording_with_no_git_above`.
// #9495: match the shared prefix; the full clause missed git's mount-boundary wording.
const NO_REPO_STDERR_PREFIX: &str = "not a git repository (or any ";

/// Whether git already has a repository for the directory.
///
/// Why: "is this a repo" must catch MORE than a work tree — a bare repository
/// answers `rev-parse --show-toplevel` with a failure while being very much a
/// repository, and `git init` there re-initializes it. `rev-parse --git-dir`
/// answers the broader question once: a work tree at any depth, a bare repo, or
/// the inside of a `.git` directory all report `Present`.
/// Test: `auto_init_leaves_a_repo_root_alone`,
/// `auto_init_does_not_init_inside_another_work_tree`,
/// `auto_init_leaves_a_bare_repository_alone`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RepoContext {
    /// Git reports a repository for this directory.
    Present,
    /// Git reports no repository at or above this directory.
    Absent,
    /// #14431: this directory is in a bare repository git cannot read; why.
    UnreadableBare(String),
}

/// Why a sanity guard refused to create a repository.
///
/// Why: `git init` writes a `.git` directory that git then treats as a
/// project root for every descendant. In `$HOME` or at `/` that is a
/// long-lived mistake nobody asked for, so those two directories refuse
/// rather than initialize. #7749: a workspace parent is the same mistake one
/// level down — the `.git` adopts every child project instead of every sibling
/// directory — and a scan that could not finish cannot rule one out.
/// Test: `plan_refuses_the_home_directory`, `plan_refuses_the_filesystem_root`,
/// `plan_refuses_a_workspace_parent`, `plan_refuses_an_unfinished_scan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutoInitRefusal {
    /// The directory is the operator's home directory.
    HomeDirectory,
    /// The directory is the filesystem root.
    FilesystemRoot,
    /// #7749: a git repository lives beneath the directory, which makes it a
    /// workspace parent. Carries the child repository the scan found.
    WorkspaceParent(PathBuf),
    /// #7749: the downward scan stopped before checking everything, so a child
    /// repository cannot be ruled out. Fails closed — nothing is initialized.
    ScanIncomplete(ScanIncomplete),
    /// #14431: the directory is in a bare repository git cannot read. Carries
    /// git's reason. A repository created there would hide the damaged one.
    UnreadableRepository(String),
}

/// The decision [`ensure_git_repo`] acts on.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AutoInitPlan {
    /// A repository is already here — do nothing.
    AlreadyGit,
    /// No repository and no guard fired — run `git init`.
    Init,
    /// No repository, but a guard refused to create one.
    Refuse(AutoInitRefusal),
}

/// What [`ensure_git_repo`] actually did.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AutoInitOutcome {
    /// The directory already had a repository; nothing was written.
    AlreadyGit,
    /// `git init` ran here.
    Initialized,
    /// A sanity guard refused; the reason was printed to stderr.
    Refused(AutoInitRefusal),
    /// The path is not an existing directory, so there is nothing to
    /// initialize. The caller's own resolution error is the better message,
    /// so this arm stays silent and writes nothing.
    NotADirectory,
}

impl AutoInitOutcome {
    /// Whether the directory is in a bare repository git cannot read (#14431).
    ///
    /// Why: no origin can be read there either, so a caller starts its session
    /// in place instead of asking git for one.
    /// Test: `a_damaged_bare_repository_is_reported_when_no_policy_is_at_risk_14431`.
    pub(crate) fn is_unreadable_repository(&self) -> bool {
        matches!(
            self,
            Self::Refused(AutoInitRefusal::UnreadableRepository(_))
        )
    }
}

/// Does a failed `git rev-parse` stderr mean "there is no repository here"?
///
/// Why: see [`NO_REPO_STDERR_PREFIX`] — a substring test on the short phrase
/// also matches a BROKEN repository, and auto-initializing over one of those is
/// the worst thing this module could do. Fails closed: an unrecognised failure
/// is not "no repository". The match is necessary, not sufficient:
/// [`classify_rev_parse_failure`] also requires no `.git` above.
/// What: `true` only when [`NO_REPO_STDERR_PREFIX`] appears in `stderr`.
/// Test: `no_repo_stderr_matches_the_long_phrase`,
/// `no_repo_stderr_rejects_the_stale_worktree_pointer`.
pub(crate) fn stderr_means_no_repository(stderr: &str) -> bool {
    // #9495: the prefix also accepts git's mount-boundary wording.
    stderr.contains(NO_REPO_STDERR_PREFIX)
}

/// Decide what to do about `dir`, given git's verdict, the home directory, and
/// a downward scan for child repositories.
///
/// Why: the whole decision, free of process spawning and filesystem access, so
/// every arm is asserted directly. `context` is checked FIRST so a home
/// directory (or `/`) that IS already a repository keeps behaving exactly as it
/// does today — the guards only ever prevent a NEW repository.
/// What: `AlreadyGit` when git reports a repository; `Refuse` when `dir` is in
/// a bare repository git cannot read (#14431), the filesystem root or the home
/// directory; `Init` otherwise. #7749: `Init` is
/// reached only through `scan`, which is `Clear` exactly when a completed walk
/// found no repository beneath `dir` — `Found` and `Incomplete` both refuse, so
/// a workspace parent never gets a `.git` and an unfinished walk never reads as
/// absence. `scan` is a closure, so the walk costs nothing on the arms decided
/// before it. `dir` and `home` are expected canonicalized by the caller so the
/// comparison is not defeated by a symlinked `$HOME`.
/// Test: `plan_initializes_a_plain_directory`, `plan_refuses_the_home_directory`,
/// `plan_refuses_the_filesystem_root`,
/// `plan_leaves_an_existing_repo_alone_even_in_the_home_directory`,
/// `plan_refuses_a_workspace_parent`, `plan_refuses_an_unfinished_scan`,
/// `plan_does_not_scan_when_an_earlier_guard_already_decided`.
pub(crate) fn plan_auto_init(
    dir: &Path,
    home: Option<&Path>,
    context: RepoContext,
    scan: impl FnOnce() -> ChildRepoScan,
) -> AutoInitPlan {
    match context {
        RepoContext::Present => return AutoInitPlan::AlreadyGit,
        RepoContext::UnreadableBare(why) => {
            return AutoInitPlan::Refuse(AutoInitRefusal::UnreadableRepository(why));
        }
        RepoContext::Absent => {}
    }
    if dir.parent().is_none() {
        return AutoInitPlan::Refuse(AutoInitRefusal::FilesystemRoot);
    }
    if home == Some(dir) {
        return AutoInitPlan::Refuse(AutoInitRefusal::HomeDirectory);
    }
    // #7749: a `.git` here would become an ancestor repository for every child
    // project, so only a scan that finished and found nothing may initialize.
    match scan() {
        ChildRepoScan::Clear => AutoInitPlan::Init,
        ChildRepoScan::Found(child) => {
            AutoInitPlan::Refuse(AutoInitRefusal::WorkspaceParent(child))
        }
        ChildRepoScan::Incomplete(stop) => {
            AutoInitPlan::Refuse(AutoInitRefusal::ScanIncomplete(stop))
        }
    }
}

/// The one-line notice printed after a successful `git init`.
///
/// Test: `initialized_message_names_the_directory`.
pub(crate) fn initialized_message(dir: &Path) -> String {
    format!("tm: initialized git in {}", dir.display())
}

/// The stderr notice printed when a sanity guard refuses.
///
/// Why: a refusal that does not say WHY reads as a malfunction. Each arm names
/// the directory and the specific reason it is not a project. #7749: the two
/// scan arms carry what the scan learned — the child repository, or what
/// stopped the walk — so the operator can act on it rather than re-deriving it.
/// #7749 review: they also carry their OWN remedy. "Run tm from a project
/// directory" is right for `$HOME` and `/`, and wrong for a scan arm — tm was
/// run from a directory the operator considers a project, and
/// a very large plain directory can exhaust
/// [`trusty_mpm::core::child_repo_scan::PROJECT_SCAN_BUDGET`] and hit
/// [`AutoInitRefusal::ScanIncomplete`]. Both scan arms give the
/// remedy `SeedRefusal::ScanIncomplete` gives.
/// Test: `refusal_message_names_the_home_directory`,
/// `refusal_message_names_the_filesystem_root`,
/// `refusal_message_names_the_child_repository`,
/// `refusal_message_says_what_stopped_the_scan`,
/// `a_damaged_bare_repository_is_reported_when_no_policy_is_at_risk_14431`.
pub(crate) fn refusal_message(refusal: &AutoInitRefusal, dir: &Path) -> String {
    // #7749: a directory tm cannot rule out is still one the operator can
    // settle themselves, so the scan arms point at `git init` here first and
    // at the actual project directory second.
    let scan_remedy = format!(
        "If {dir} is a single project, run `git init` there yourself and retry; otherwise run \
         tm from the actual project directory.",
        dir = dir.display()
    );
    const SITE_REMEDY: &str = "Run tm from a project directory.";
    let (reason, remedy) = match refusal {
        AutoInitRefusal::HomeDirectory => (
            "that is your home directory, not a project".to_string(),
            SITE_REMEDY.to_string(),
        ),
        AutoInitRefusal::FilesystemRoot => (
            "that is the filesystem root, not a project".to_string(),
            SITE_REMEDY.to_string(),
        ),
        AutoInitRefusal::WorkspaceParent(child) => (
            format!(
                "{} is a git repository beneath it, so a .git here would become an ancestor \
                 repository for that project and every other one under this directory",
                child.display()
            ),
            scan_remedy,
        ),
        AutoInitRefusal::ScanIncomplete(stop) => (
            format!("tm could not rule out git repositories beneath it ({stop})"),
            scan_remedy,
        ),
        AutoInitRefusal::UnreadableRepository(why) => (
            format!("a bare repository is there that git cannot read ({why})"),
            "Repair the repository.".to_string(),
        ),
    };
    format!(
        "tm: not initializing git in {} — {reason}. {remedy}",
        dir.display()
    )
}

/// The prerequisite error for a missing `git` executable.
///
/// Why: the owner directive is "install git in the directory" — a repository,
/// not the git binary. When `git` itself is absent there is nothing this
/// module can do, and the error has to name git so the operator's next move is
/// obvious. Nothing has been written at the point this fires.
/// Test: `missing_git_error_names_git_and_the_directory`,
/// `ensure_reports_a_missing_git_executable_without_writing`.
pub(crate) fn missing_git_error(dir: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "`git` was not found on PATH — tm needs it to work in '{}'. \
         Install git and re-run; nothing in that directory was changed.",
        dir.display()
    )
}

/// Run `git -C <dir> <args>` and capture its output.
///
/// Why: both git calls in this module need the same spawn-failure mapping, and
/// a `NotFound` spawn error is the prerequisite case rather than a git failure.
/// `program` is a parameter purely so the missing-executable path is testable
/// without mutating `PATH` for the whole test binary.
/// Test: `ensure_reports_a_missing_git_executable_without_writing`.
fn run_git(program: &str, dir: &Path, args: &[&str]) -> anyhow::Result<std::process::Output> {
    std::process::Command::new(program)
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                missing_git_error(dir)
            } else {
                anyhow::anyhow!(
                    "could not run `git {}` in '{}': {e}",
                    args.join(" "),
                    dir.display()
                )
            }
        })
}

/// Ask git whether `dir` already has a repository.
///
/// What: `git -C <dir> rev-parse --git-dir`. Success is [`RepoContext::Present`];
/// a failure is classified by [`classify_rev_parse_failure`]. #14431: before
/// that, the files are asked for a bare repository: one git cannot read is
/// [`RepoContext::UnreadableBare`] whatever git said, and a readable one is
/// never [`RepoContext::Absent`].
/// Test: `auto_init_leaves_a_bare_repository_alone`,
/// `auto_init_initializes_a_plain_directory`,
/// `auto_init_never_initializes_in_a_damaged_bare_repository_14431`,
/// `auto_init_leaves_a_bare_repository_git_did_not_find_alone_14431`.
fn repo_context(program: &str, dir: &Path) -> anyhow::Result<RepoContext> {
    let out = run_git(program, dir, &["rev-parse", "--git-dir"])?;
    if out.status.success() {
        return Ok(RepoContext::Present);
    }
    let bare = read_bare_repository(dir);
    if let Some(Err(why)) = bare {
        return Ok(RepoContext::UnreadableBare(why));
    }
    match classify_rev_parse_failure(dir, &String::from_utf8_lossy(&out.stderr))? {
        RepoContext::Absent if bare.is_some() => Ok(RepoContext::Present),
        context => Ok(context),
    }
}

/// What a failed `git rev-parse --git-dir` means for `dir`.
///
/// Why: git's "no repository" message is not proof there is no repository.
/// Git prints it whenever discovery stopped before it reached one — an
/// unreadable `.git`, `GIT_CEILING_DIRECTORIES`, or a filesystem boundary — and
/// a `git init` there nests a second repository inside the real checkout
/// (#9495). `symlink_metadata` on an ancestor `.git` needs only the parent's
/// search bit, so it is a witness git does not use. Mirrors
/// `untracked_sync::classify_rev_parse_failure`.
/// What: [`RepoContext::Absent`] only when [`stderr_means_no_repository`]
/// holds AND no ancestor of the canonical `dir` (itself included) has a `.git`
/// entry. Every other failure is an `Err` carrying git's own stderr, the same
/// contract as any unreadable verdict: reported, never initialized over. A
/// failed canonicalization is an `Err` too, because `Path::ancestors` walks
/// lexically and a non-canonical chain can skip the real `.git`.
/// Test: `auto_init_refuses_the_classic_no_repo_wording_under_a_real_git`,
/// `classify_accepts_the_mount_boundary_wording_with_no_git_above`,
/// `classify_refuses_the_mount_boundary_wording_under_a_real_git`,
/// `classify_keeps_every_other_failure_an_error`.
fn classify_rev_parse_failure(dir: &Path, stderr: &str) -> anyhow::Result<RepoContext> {
    let cannot_tell = |why: &str| {
        anyhow::anyhow!(
            "cannot tell whether '{}' is a git repository: {why}{}",
            dir.display(),
            stderr.trim()
        )
    };
    if !stderr_means_no_repository(stderr) {
        return Err(cannot_tell(""));
    }
    // #9495: the wording alone is not absence; a `.git` at or above `dir` is a
    // real repository git could not read, so it refuses rather than inits.
    let canonical = dir
        .canonicalize()
        .map_err(|e| cannot_tell(&format!("could not resolve the path ({e}); git said: ")))?;
    match canonical
        .ancestors()
        .find(|p| p.join(".git").symlink_metadata().is_ok())
    {
        None => Ok(RepoContext::Absent),
        Some(root) => Err(cannot_tell(&format!(
            "git reported no repository, but {} exists, so the repository is real and could \
             not be read; git said: ",
            root.join(".git").display()
        ))),
    }
}

/// Make `dir` a git repository when it is a plain directory (#6274).
///
/// Why: the entry point both `tm` (guided default) and `tm launch` call before
/// project detection, so a plain directory becomes an ordinary no-origin git
/// project instead of a refusal. It never touches a directory that already has
/// a repository, so every path that works today is unchanged.
/// What: probes with [`repo_context`], decides with [`plan_auto_init`], runs
/// `git init` and prints [`initialized_message`] for the `Init` arm, prints
/// [`refusal_message`] for the `Refuse` arm. #7749: the `scan` seam
/// [`plan_auto_init`] consults is [`scan_for_child_repo_within`] over `dir`
/// itself with [`PROJECT_SCAN_BUDGET`] (#10461),
/// evaluated only when no cheaper guard already decided. Errors only when `git`
/// is missing (see [`missing_git_error`]), when git's verdict is unreadable,
/// when `git init` itself fails, or when `dir` is in a bare repository git
/// cannot read and an owner policy could be missed (#14431).
/// Test: `auto_init_initializes_a_plain_directory`,
/// `auto_init_refuses_a_workspace_parent_with_a_deep_child_repository`,
/// `auto_init_refuses_when_the_downward_scan_cannot_finish`,
/// `auto_init_initializes_a_project_wider_than_the_workspace_budget`, and the rest of
/// `auto_git_init_tests.rs`.
pub(crate) fn ensure_git_repo(dir: &Path) -> anyhow::Result<AutoInitOutcome> {
    ensure_git_repo_with(dir, dirs::home_dir().as_deref(), GIT_PROGRAM)
}

/// [`ensure_git_repo`] with the home directory and the git executable injected.
///
/// Why: the two pieces of ambient state this decision depends on. Injecting
/// them lets the guard and prerequisite arms be tested without mutating `$HOME`
/// or `PATH` for the whole test binary.
/// Test: `auto_init_refuses_the_home_directory`,
/// `ensure_reports_a_missing_git_executable_without_writing`.
pub(crate) fn ensure_git_repo_with(
    dir: &Path,
    home: Option<&Path>,
    program: &str,
) -> anyhow::Result<AutoInitOutcome> {
    ensure_git_repo_checked(dir, home, program, |cwd| Ok(refuse_unknown_owner(cwd)?))
}

/// [`ensure_git_repo_with`] with the owner check injected.
///
/// Why: the production check reads the host's repos root and owner configs.
/// What: `owner_known` runs only for a bare repository git cannot read, before
/// anything is printed or written; its error is this function's (#14431).
/// Test: `a_damaged_bare_repository_is_refused_when_a_policy_is_at_risk_14431`,
/// `a_damaged_bare_repository_is_reported_when_no_policy_is_at_risk_14431`.
fn ensure_git_repo_checked(
    dir: &Path,
    home: Option<&Path>,
    program: &str,
    owner_known: impl FnOnce(&Path) -> anyhow::Result<()>,
) -> anyhow::Result<AutoInitOutcome> {
    // A path that is not an existing directory is the caller's error to
    // report — `tm launch --dir /nope` already says so, and creating anything
    // there would be worse than that message.
    if !dir.is_dir() {
        return Ok(AutoInitOutcome::NotADirectory);
    }
    let context = repo_context(program, dir)?;
    if matches!(context, RepoContext::UnreadableBare(_)) {
        owner_known(dir)?;
    }
    let canonical = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
    let home_canonical = home.map(|h| h.canonicalize().unwrap_or_else(|_| h.to_path_buf()));
    // #7749: the downward scan is the last guard consulted, so it runs only for
    // a directory git already reported as having no repository at all.
    match plan_auto_init(&canonical, home_canonical.as_deref(), context, || {
        // #10461: the project budget; exhaustion still refuses.
        scan_for_child_repo_within(dir, None, PROJECT_SCAN_BUDGET)
    }) {
        AutoInitPlan::AlreadyGit => Ok(AutoInitOutcome::AlreadyGit),
        AutoInitPlan::Refuse(refusal) => {
            eprintln!("{}", refusal_message(&refusal, dir));
            Ok(AutoInitOutcome::Refused(refusal))
        }
        AutoInitPlan::Init => {
            let out = run_git(program, dir, &["init"])?;
            if !out.status.success() {
                anyhow::bail!(
                    "`git init` failed in '{}': {}",
                    dir.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            eprintln!("{}", initialized_message(dir));
            Ok(AutoInitOutcome::Initialized)
        }
    }
}

#[cfg(test)]
#[path = "auto_git_init_tests.rs"]
mod tests;
