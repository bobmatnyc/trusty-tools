//! Where a project's `.trusty-mpm/` harness state lives (#4832).
//!
//! Why: the owner ruling (2026-08-04) is that a worktree holds the mutable,
//! tracked working set — code, config, docs — and nothing else. Harness state
//! belongs to the PROJECT, not to the branch that happens to be checked out.
//! Every writer used to join `.trusty-mpm` onto whatever directory it was
//! handed, so one project accumulated a `.trusty-mpm/` per worktree, a bare `tm`
//! run from a subdirectory seeded one there, and a launch outside any repository
//! scattered one wherever the operator's shell happened to be standing.
//! What: [`harness_root_for`] answers "which checkout owns this project's
//! harness state" from git itself, then [`harness_dir`], [`framework_dir`] and
//! [`session_dir`] compose the three directories the ruling defines —
//! `framework/` (project-stable config), `sessions/<id>/` (per-session output),
//! and `logs/`. [`session_scope`] resolves the `<id>` segment.
//! Test: `harness_root_is_the_main_checkout_for_a_worktree`,
//! `harness_root_maps_a_base_clone_back_to_the_project`,
//! `harness_root_for_is_none_outside_a_git_repo`,
//! `session_dir_is_per_session_under_the_harness_root`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::session_manager::worktree_registry::is_bare_shaped;
use crate::session_manager::worktree_safety::git_command;

/// The project-local harness directory name.
///
/// Why: one literal, so a writer cannot spell it differently from a reader.
/// What: `.trusty-mpm`.
/// Test: `harness_dir_is_under_the_harness_root`.
pub const HARNESS_DIR: &str = ".trusty-mpm";

/// Subdirectory holding project-stable framework config (`manifest.toml`).
///
/// Why: the ruling separates project-stable config from per-session output;
/// this is the config half, and an operator MAY track it.
/// What: `framework`.
/// Test: `framework_dir_is_under_the_harness_dir`.
pub const FRAMEWORK_DIR: &str = "framework";

/// Subdirectory holding per-session output.
///
/// Why: compiled instructions are session-scoped, not project-scoped — that is
/// what removes the concurrent-session overwrite by construction.
/// What: `sessions`.
/// Test: `session_dir_is_per_session_under_the_harness_root`.
pub const SESSIONS_DIR: &str = "sessions";

/// The shared bare clone trusty-mpm provisioned inside a managed project
/// before #4270.
///
/// Why: `provisioner::workspace` used to clone the shared base into
/// `<project>/.base` and add every managed session's worktree from THERE, so
/// those worktrees' git common dir is the bare clone — a directory INSIDE the
/// project, not the project. #4270 retired that store: provisioning now clones
/// the base into `<project>` itself and puts worktrees at
/// `<project>/.worktrees/<id>`, matching the in-project path. Existing `.base`
/// stores were deliberately NOT migrated, so this mapping stays load-bearing
/// for every worktree already under one, and the name is also what
/// `provisioner::workspace`'s own guard checks before refusing to clone over a
/// live legacy store.
/// What: `.base`. The name alone is never sufficient — see
/// [`map_base_clone_to_project`], which also requires the directory to be a
/// BARE repository before rewriting it.
/// Test: `harness_root_maps_a_base_clone_back_to_the_project`,
/// `harness_root_for_a_non_bare_repo_named_base_is_itself`,
/// `migrate_old_layout_aside_refuses_a_dir_holding_a_dot_base_store`.
pub(crate) const BASE_CLONE_DIRNAME: &str = ".base";

/// Name the protected state `dir` holds, or `None` when it holds none.
///
/// Why (#4270): two call sites decide whether a directory may be renamed aside
/// — `provisioner::workspace`'s stale-base recovery hint and
/// `daemon::managed_routes::inproject::migrate_old_layout_aside`. Both used to
/// ask a narrower question (is there a `.base`? is there a `.git`?) and both
/// were wrong in the same way: the thing that must never be moved is any
/// directory git or trusty-mpm keeps real state in. Renaming one orphans every
/// worktree beneath it, which is the #3605 failure with the project directory
/// as its target. One predicate means the two guards cannot drift apart.
///
/// The probe is deliberately fail-SAFE rather than accurate. `Path::exists`
/// answers `false` for a directory it lacks permission to stat, so an EACCES
/// blip on `.git` reads exactly like a project with no git directory at all —
/// and the caller then renames live work. Anything that is not a definite
/// `NotFound` therefore counts as present: the cost of a false positive is a
/// refusal the operator can act on, the cost of a false negative is lost work.
/// What: returns the first of `.git`, `.base`, the CONFIGURED worktree base, or
/// the built-in `.worktrees` found under `dir`, so the caller's message can name
/// what it found; `None` only when all are definitely absent.
///
/// #5204 widened this from a fixed triple to include a retargeted worktree base.
/// Both the configured name and `.worktrees` are probed: a checkout that held
/// worktrees before the retarget still holds them after, and moving it aside
/// would orphan them just the same. Returns `String` rather than `&'static str`
/// because the configured name is resolved at runtime.
/// Test: `protected_state_in_names_each_protected_entry`,
/// `protected_state_in_is_none_for_a_foreign_directory`,
/// `protected_state_in_treats_an_unreadable_entry_as_present`.
pub(crate) fn protected_state_in(dir: &Path) -> Option<String> {
    // #5204: DETECTION site — probe the configured base AND the built-in one.
    let names = crate::session_manager::decommission::worktree_dir_names();
    [
        ".git",
        BASE_CLONE_DIRNAME,
        names.creation_name(),
        trusty_common::workspace_layout::DEFAULT_WORKTREES_DIRNAME,
    ]
    .into_iter()
    .find(|name| {
        !matches!(
            std::fs::symlink_metadata(dir.join(name)),
            Err(ref e) if e.kind() == std::io::ErrorKind::NotFound
        )
    })
    .map(str::to_string)
}

/// Environment variable carrying the managed session id inside a tm pane.
///
/// // #8233: `pub` so `runtime::launch_spec` sets the same name it is read from
/// here. The pane-shell `export` that used to publish it is now an `env` entry
/// on the spawned process, and a second spelling of the name would silently
/// break the in-place relaunch (#2023 component C).
pub const MANAGED_SESSION_ID_ENV: &str = "TM_MANAGED_SESSION_ID";

/// Session-directory segment for a launch with no managed session identity.
///
/// Why: three of the six production `prepare_session` call sites (in-place
/// start, standalone load, deploy-validate repair) run BEFORE any session id
/// exists, and `tm connect` never mints one at all. They still need a
/// deterministic, project-local directory, and inventing a fresh id per call
/// would strew unreachable directories that no later reader could match to a
/// session.
/// What: `local` — one bucket per project for unmanaged launches, which is
/// still strictly narrower than the single per-project file it replaces.
/// Test: `session_scope_falls_back_to_the_unmanaged_bucket`.
pub const UNMANAGED_SESSION_SCOPE: &str = "local";

/// The checkout that owns `dir`'s harness state, or `None` outside git.
///
/// Why: a worktree must never accumulate harness state, and the only
/// authoritative answer to "which checkout is this worktree a worktree OF" is
/// git's own shared git directory. `None` is the load-bearing result: it means
/// `dir` is not inside any git working tree, which is the condition
/// `tm session start` refuses on rather than scattering `.trusty-mpm/` into an
/// arbitrary shell directory (#4832 defect 5).
/// What: probes git through the hardened [`git_command`] (which strips the
/// environment variables that could point git at a different repository) and
/// branches on the ONE distinction that matters — whether `dir` sits in a
/// linked worktree, i.e. whether `--git-dir` differs from `--git-common-dir`.
///
/// - Not a linked worktree, not bare: `dir` is in a working tree that owns its
///   own state, so the answer is `--show-toplevel`. This is deliberately NOT
///   derived from the git directory, because for a submodule
///   (`<super>/.git/modules/<name>`) and for a `--separate-git-dir` checkout
///   (`<store>.git`) the git directory is not inside the working tree at all.
/// - Not a linked worktree, bare: there is no working tree, so the repository
///   directory is the root — modulo [`map_base_clone_to_project`].
/// - A linked worktree: git's SHARED directory identifies the checkout it
///   belongs to. `<main>/.git` → the main checkout; anything else is a
///   repository directory, again modulo [`map_base_clone_to_project`].
///
/// In a bare repository git answers only a call that names it; see
/// [`try_harness_root_for`]. Any failed probe returns `None`, never a guess, so
/// a caller that must tell a failure from "no repository" asks that function.
/// Test: `harness_root_is_the_main_checkout_for_a_worktree`,
/// `harness_root_for_a_bare_repository_is_its_directory_14431`,
/// `harness_root_maps_a_base_clone_back_to_the_project`,
/// `harness_root_for_is_none_outside_a_git_repo`,
/// `harness_root_is_the_repo_root_from_a_subdirectory`,
/// `harness_root_for_a_non_bare_repo_named_base_is_itself`,
/// `harness_root_for_a_submodule_is_the_submodule_checkout`,
/// `harness_root_for_a_separate_git_dir_checkout_is_the_working_tree`.
pub fn harness_root_for(dir: &Path) -> Option<PathBuf> {
    resolve_root(dir).ok().flatten()
}

/// [`harness_root_for`], with a failed git read kept apart from "no repository".
///
/// Why: a launch skips the owner policy where there is no repository, so a
/// failure that reads the same way drops the policy in silence (#14431).
/// What: `Ok(None)` only when the files show no repository at or above `dir`;
/// `Err` with the reason when they show one that git did not read, also when
/// git passed over it and answered for a repository further up.
/// Test: `a_failed_git_read_is_not_no_repository_14431`,
/// `a_bare_repository_inside_a_checkout_has_no_root_14431`,
/// `a_damaged_repository_inside_another_is_an_error_14431`.
pub(crate) fn try_harness_root_for(dir: &Path) -> Result<Option<PathBuf>, String> {
    let root = resolve_root(dir)?;
    if root.is_some() {
        require_nearest_repository(dir)?;
    }
    Ok(root)
}

/// Require that git answers for the nearest repository at or above `dir`.
///
/// Why: git walks past a damaged `.git` directory without a word and answers
/// for the repository around it, whose owner is another one (#14431, #4734).
/// What: `Err` when the nearest `.git` that may hold a repository is not a file
/// and the git directory git reports is neither it nor below it. Git itself
/// stops at a `.git` file.
/// Test: `a_damaged_repository_inside_another_is_an_error_14431`.
fn require_nearest_repository(dir: &Path) -> Result<(), String> {
    let folder = launch_folder(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let Some(holder) = folder.ancestors().find(|a| may_hold_a_checkout(a)) else {
        return Ok(());
    };
    let dot_git = holder.join(".git");
    if dot_git.is_file() {
        return Ok(());
    }
    let read = git_rev_parse_path(dir, "--git-dir")?;
    let real = |p: &Path| {
        p.canonicalize()
            .map_err(|e| format!("cannot read {}: {e}", p.display()))
    };
    if real(&read)?.starts_with(real(&dot_git)?) {
        return Ok(());
    }
    Err(format!(
        "git cannot read {} and answered for {} instead",
        dot_git.display(),
        read.display()
    ))
}

/// The root git and the files give for `dir`; see [`harness_root_for`].
fn resolve_root(dir: &Path) -> Result<Option<PathBuf>, String> {
    let common_dir = match git_rev_parse_path(dir, "--git-common-dir") {
        Ok(common_dir) => common_dir,
        // #14431: git also exits 128 for a repository it does not read.
        Err(why) => return root_by_files(dir, why),
    };
    let git_dir = git_rev_parse_path(dir, "--git-dir")?;

    if git_dir == common_dir {
        if git_is_bare(dir)? {
            return Ok(Some(map_base_clone_to_project(common_dir)));
        }
        return git_rev_parse_path(dir, "--show-toplevel").map(Some);
    }

    Ok(owner_of_common_dir(common_dir))
}

/// The answer for `dir` when git gave none, for the reason `why`.
///
/// What: a bare repository outside any checkout is asked by name, and its
/// shared directory is the root, modulo [`map_base_clone_to_project`]. One
/// inside a checkout is never named, so it is `Err`, as is any other sign of a
/// repository. An empty `.git` directory is no such sign.
/// Test: see [`try_harness_root_for`].
fn root_by_files(dir: &Path, why: String) -> Result<Option<PathBuf>, String> {
    if let Some(git_dir) = bare_git_dir_outside_a_checkout(dir) {
        let common_dir = git_path(
            &git_dir,
            &[
                "--git-dir=.",
                "rev-parse",
                "--path-format=absolute",
                "--git-common-dir",
            ],
        )?;
        if configures_bare(&common_dir, "false") {
            return Err(format!(
                "{} is the git directory of a checkout, not a project",
                common_dir.display()
            ));
        }
        return Ok(Some(map_base_clone_to_project(common_dir)));
    }
    let folder = launch_folder(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    if folder
        .ancestors()
        .any(|a| is_bare_shaped(a) || may_hold_a_checkout(a))
    {
        return Err(why);
    }
    Ok(None)
}

/// Does `dir` have a `.git` entry that is, or could be, a repository?
///
/// What: `false` only for an entry that is not there or an empty directory; an
/// entry that cannot be read is `true`.
/// Test: `a_failed_git_read_is_not_no_repository_14431`.
fn may_hold_a_checkout(dir: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};

    let dot_git = dir.join(".git");
    match dot_git.symlink_metadata() {
        Ok(meta) if meta.is_dir() => {
            std::fs::read_dir(&dot_git).map_or(true, |mut entries| entries.next().is_some())
        }
        Ok(_) => true,
        Err(e) => !matches!(e.kind(), NotFound | NotADirectory),
    }
}

/// The checkout `dir`'s LINKED worktree belongs to, or `None` when `dir` is not
/// in a linked worktree (#7673).
///
/// Why: the one worktree detector in the crate. `harness_root_for` answers a
/// wider question — it also resolves plain checkouts, subdirectories and bare
/// repos to their toplevel — and a caller that only needs "is this a linked
/// worktree, and of what" must not re-parse `.git` files to find out.
/// What: `None` unless `--git-dir` differs from `--git-common-dir` (a submodule
/// and an independent clone both have them equal); otherwise the same owner
/// [`harness_root_for`] reports for a linked worktree. Any failed probe is
/// `None`.
/// Test: `linked_worktree_owner_is_the_main_checkout_only_for_a_linked_worktree`.
pub fn linked_worktree_owner(dir: &Path) -> Option<PathBuf> {
    let common_dir = git_rev_parse_path(dir, "--git-common-dir").ok()?;
    let git_dir = git_rev_parse_path(dir, "--git-dir").ok()?;
    if git_dir == common_dir {
        return None;
    }
    owner_of_common_dir(common_dir)
}

/// The checkout that owns a linked worktree's shared git directory.
///
/// What: `<main>/.git` → `<main>`; any other directory through
/// [`map_base_clone_to_project`].
/// Test: see [`linked_worktree_owner`].
fn owner_of_common_dir(common_dir: PathBuf) -> Option<PathBuf> {
    if common_dir.file_name().is_some_and(|n| n == ".git") {
        return Some(common_dir.parent()?.to_path_buf());
    }
    Some(map_base_clone_to_project(common_dir))
}

/// Rewrite a bare [`BASE_CLONE_DIRNAME`] clone to the project that contains it.
///
/// Why: `<project>/.base` is trusty-mpm's own provisioning artifact — a
/// directory INSIDE the project, not the project — so harness state resolved
/// through it belongs one level up. Bareness is part of the test, not an
/// assumption: an ordinary checkout that merely happens to be named `.base`
/// owns its own state and must resolve to ITSELF, or a plain repository would
/// write its harness state outside itself and possibly into a different
/// repository (#4841 review).
/// What: returns `repo_dir`'s parent only when `repo_dir` is named `.base` AND
/// its own configuration file says it is bare; otherwise `repo_dir` unchanged.
/// An unreadable file does not remap. git is not asked: it answers in a bare
/// repository only when the call names it.
/// Test: `harness_root_maps_a_base_clone_back_to_the_project`,
/// `harness_root_of_an_old_base_clone_without_a_project_checkout_is_the_project`,
/// `harness_root_for_a_non_bare_repo_named_base_is_itself`.
fn map_base_clone_to_project(repo_dir: PathBuf) -> PathBuf {
    if repo_dir
        .file_name()
        .is_some_and(|n| n == BASE_CLONE_DIRNAME)
        && configures_bare(&repo_dir, "true")
        && let Some(project) = repo_dir.parent()
    {
        return project.to_path_buf();
    }
    repo_dir
}

/// Is `dir` in a bare repository, judged by its files alone?
///
/// Why: [`harness_root_for`] is `None` in a bare repository that git cannot
/// read or that lies inside a checkout, exactly as in a plain directory. A
/// caller that would then advise or run `git init` asks this first; `git init`
/// in a bare repository nests a second one that hides it.
/// What: walks up from `dir` to the first directory that is a git directory,
/// whole or damaged (`holds_a_bare_repository`), or has a `.git` entry (a
/// checkout, so `false`). A git directory is bare unless its configuration says `bare = false`, as a store made by
/// `--separate-git-dir` does; an unreadable or silent configuration counts as
/// bare, so a failed read never leads to `git init`. Runs no git.
/// Test: `session_start_accepts_a_bare_repository`,
/// `session_start_refuses_the_separate_git_directory_of_a_checkout`,
/// `git_init_is_never_offered_in_a_bare_repository`,
/// `a_bare_repository_with_missing_parts_is_damaged_14431`.
pub fn in_bare_repository(dir: &Path) -> bool {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    for ancestor in dir.ancestors() {
        if holds_a_bare_repository(ancestor) {
            return !configures_bare(ancestor, "false");
        }
        if ancestor.join(".git").symlink_metadata().is_ok() {
            return false;
        }
    }
    false
}

/// The folder a launch in `dir` works in, with symlinks resolved.
///
/// Why: the check must judge that folder and not the path as typed. An empty
/// path means the current folder, and `absent/../data` ends in `data`.
/// What: the canonical path when `dir` exists. Otherwise each component is
/// taken in turn: `..` leaves the folder reached so far, and a component that
/// is not there keeps its name, so an ordinary folder that does not exist yet
/// is a plain answer. An error when the current folder cannot be read, when a
/// symlink leads nowhere, or when a component cannot be read.
/// Test: `connect_bare_shape_behind_an_absent_folder_is_refused`,
/// `connect_bare_shape_check_refuses_a_link_to_nowhere`,
/// `connect_bare_shape_check_accepts_an_ordinary_absent_folder`,
/// `start_with_an_empty_path_in_a_bare_shape_is_refused`.
fn launch_folder(dir: &Path) -> std::io::Result<PathBuf> {
    use std::io::ErrorKind::{NotADirectory, NotFound};

    let dir = if dir.as_os_str().is_empty() {
        std::env::current_dir()?
    } else {
        std::path::absolute(dir)?
    };
    if let Ok(real) = dir.canonicalize() {
        return Ok(real);
    }
    let mut at = PathBuf::new();
    for component in dir.components() {
        if component == std::path::Component::ParentDir {
            at.pop();
            continue;
        }
        at.push(component);
        match at.canonicalize() {
            Ok(real) => at = real,
            Err(e)
                if matches!(e.kind(), NotFound | NotADirectory)
                    && at.symlink_metadata().is_err() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(at)
}

/// The checkout around `dir`, when `dir` is in a bare-shaped folder inside it.
///
/// Why: a checkout can track a folder with the shape of a git directory, and
/// git run there takes that folder's configuration instead of the checkout's.
/// What: walks up from `dir`, which must come from [`launch_folder`]. `Some`
/// holds the first directory with a `.git` entry (directory, file or symlink)
/// when a bare-shaped folder lies below it on the way; `None` otherwise, so a
/// linked worktree and a bare repository outside a checkout are both `None`.
/// Neither the folder's name nor its configuration is considered. Runs no git.
/// Test: `session_start_bare_shape_is_refused_whatever_its_config_says`,
/// `session_start_bare_shape_is_refused_below_its_root`,
/// `session_start_bare_shape_outside_a_checkout_is_accepted`,
/// `session_start_bare_shape_worktree_inside_a_checkout_is_accepted`.
fn checkout_around_bare_shape(dir: &Path) -> Option<PathBuf> {
    let mut below_bare_shape = false;
    for ancestor in dir.ancestors() {
        if ancestor.join(".git").symlink_metadata().is_ok() {
            return below_bare_shape.then(|| ancestor.to_path_buf());
        }
        below_bare_shape |= is_bare_shaped(ancestor);
    }
    None
}

/// The git directory of the bare repository `dir` is in, outside any checkout.
///
/// Why: git answers there only when the call names that directory. Inside a
/// checkout the folder must not be read, so it is never named.
/// What: the nearest directory at or above `dir` that is a bare repository,
/// whole or damaged (`holds_a_bare_repository`), when no directory on the way
/// up to the root has a `.git` entry; otherwise `None`, as for a linked worktree, a checkout and a path that cannot be resolved.
/// Runs no git.
/// Test: `start_bare_shape_outside_a_checkout_passes_the_account_step`,
/// `start_bare_shape_with_an_unproven_account_is_refused`.
pub(crate) fn bare_git_dir_outside_a_checkout(dir: &Path) -> Option<PathBuf> {
    let folder = launch_folder(dir).ok()?;
    let mut ancestors = folder.ancestors();
    if ancestors.any(|a| a.join(".git").symlink_metadata().is_ok()) {
        return None;
    }
    let git_dir = folder.ancestors().find(|a| holds_a_bare_repository(a))?;
    Some(git_dir.to_path_buf())
}

/// Is `dir` a bare repository, whole or with parts of it missing?
///
/// Why: a bare repository without `HEAD`, `objects` or `refs` has not the shape
/// of one any more, and read as a plain folder (#14431).
/// What: the shape ([`is_bare_shaped`]), or [`is_what_a_bare_repository_left`].
/// Test: `a_bare_repository_with_missing_parts_is_damaged_14431`,
/// `an_ordinary_folder_with_names_of_a_bare_repository_is_none_14431`.
fn holds_a_bare_repository(dir: &Path) -> bool {
    is_bare_shaped(dir) || is_what_a_bare_repository_left(dir)
}

/// Is `dir` the rest of a bare repository that lost some of its parts?
///
/// Why: `HEAD`, `objects`, `refs` and `config` are names any folder can have,
/// so no name counts, only what git writes (#14431).
/// What: one sign, with no `.git` in `dir`: a `config` file with the key
/// `repositoryformatversion`, which every `git init` and `git clone` writes. A
/// `config` that cannot be read rules nothing out, so there one of `HEAD`,
/// `objects` and `refs` is enough. Runs no git.
/// Test: `a_bare_repository_with_missing_parts_is_damaged_14431`,
/// `an_ordinary_folder_with_names_of_a_bare_repository_is_none_14431`,
/// `an_unreadable_config_beside_a_part_of_a_bare_repository_is_damaged_14431`.
fn is_what_a_bare_repository_left(dir: &Path) -> bool {
    use std::io::ErrorKind::{NotADirectory, NotFound};

    let present = |name: &str| dir.join(name).symlink_metadata().is_ok();
    if present(".git") {
        return false;
    }
    let config = dir.join("config");
    let text = match config.metadata() {
        // A folder or a pipe called `config` is not git's, and is never opened.
        Ok(meta) if !meta.is_file() => return false,
        Ok(_) => std::fs::read(&config),
        Err(e) => Err(e),
    };
    match text {
        Ok(bytes) => String::from_utf8_lossy(&bytes).lines().any(|line| {
            let line = line.trim_start().to_ascii_lowercase();
            line.starts_with("repositoryformatversion")
        }),
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => false,
        Err(_) => ["HEAD", "objects", "refs"].into_iter().any(present),
    }
}

/// Whether git can read the bare repository `dir` is in, outside any checkout.
///
/// Why: git says "not a git repository" for a plain folder and for a bare
/// repository it cannot read, and `git init` in the second hides it (#14431).
/// What: `None` where the files show no such repository; `Some(Err)` with the
/// reason when they show one git cannot read; `Some(Ok)` for a readable one.
/// Test: `a_damaged_bare_repository_is_told_from_a_plain_folder_14431`.
pub fn read_bare_repository(dir: &Path) -> Option<Result<(), String>> {
    bare_git_dir_outside_a_checkout(dir)?;
    Some(try_harness_root_for(dir).map(|_| ()))
}

/// Refuse a launch from a bare-shaped folder that lies inside a checkout.
///
/// Why: git in the launched session would take that folder's configuration, not
/// the project's. A launch asks this before any write and any git call there.
/// What: an error naming the checkout to start in when
/// `checkout_around_bare_shape` finds one, and an error when `launch_folder`
/// cannot tell which folder `dir` is; otherwise `Ok(())`. The folder's name
/// gives no exemption, and the text fits every launch command.
/// Test: `session_start_bare_shape_in_a_clone_is_refused_before_its_config_is_used`,
/// `session_start_bare_shape_named_base_is_refused_inside_a_checkout`,
/// `session_start_bare_shape_is_refused_below_a_git_file_or_symlink`,
/// `connect_bare_shape_in_a_checkout_is_refused_before_any_write`,
/// `launch_session_bare_shape_in_a_checkout_is_refused`,
/// `connect_session_bare_shape_in_a_checkout_is_refused`,
/// `meta_resolve_project_bare_shape_in_a_checkout_is_refused`,
/// `prompt_bare_shape_in_a_checkout_is_refused_before_any_write`,
/// `validate_workdir_bare_shape_in_a_checkout_is_refused`,
/// `register_session_bare_shape_in_a_checkout_is_refused`.
pub fn refuse_bare_shape_in_a_checkout(dir: &Path) -> anyhow::Result<()> {
    let folder = launch_folder(dir).map_err(|e| {
        anyhow::anyhow!(
            "cannot tell which folder '{}' is ({e}); `tm` does not start a session there",
            dir.display()
        )
    })?;
    let Some(checkout) = checkout_around_bare_shape(&folder) else {
        return Ok(());
    };
    anyhow::bail!(
        "{} is in a folder with the layout of a bare git repository, inside the \
         checkout {}. `tm` does not start a session there, because git would use \
         that folder's own configuration. Start in the project folder instead: {}",
        folder.display(),
        checkout.display(),
        checkout.display()
    )
}

/// Does the git directory `repo_dir` carry `bare = <value>` in its own files?
///
/// What: `config`, and `config.worktree`, where git moves the key once
/// per-worktree configuration is on. Any read error is `false`.
/// Test: `harness_root_maps_a_base_clone_back_to_the_project`,
/// `harness_root_for_a_non_bare_repo_named_base_is_itself`.
fn configures_bare(repo_dir: &Path, value: &str) -> bool {
    let wanted = format!("bare={value}");
    ["config", "config.worktree"].iter().any(|name| {
        std::fs::read_to_string(repo_dir.join(name)).is_ok_and(|text| {
            text.lines().any(|line| {
                let line: String = line.split_whitespace().collect();
                line.eq_ignore_ascii_case(&wanted)
            })
        })
    })
}

/// [`harness_root_for`], falling back to `dir` itself.
///
/// Why: the library must still produce a deterministic, project-local path for
/// a caller that is legitimately outside a repository — hermetic tests, and the
/// `tm connect`/standalone paths that operate on a directory the operator
/// named. The fallback is `dir` and never a global location: a non-git launch
/// is REFUSED at the CLI boundary (`tm session start`), so this is a
/// last-resort default, not a silent success path.
/// What: `harness_root_for(dir).unwrap_or_else(|| dir.to_path_buf())`.
/// Test: `harness_root_falls_back_to_the_given_dir_outside_git`.
pub fn harness_root(dir: &Path) -> PathBuf {
    harness_root_for(dir).unwrap_or_else(|| dir.to_path_buf())
}

/// `<harness-root>/.trusty-mpm`.
///
/// Why: every project-local harness write resolves its directory here, so a
/// worktree cannot grow one.
/// What: [`harness_root`] joined with [`HARNESS_DIR`].
/// Test: `harness_dir_is_under_the_harness_root`.
pub fn harness_dir(dir: &Path) -> PathBuf {
    harness_root(dir).join(HARNESS_DIR)
}

/// A pass-scoped memo of [`harness_root_for`] answers, keyed by the queried dir.
///
/// Why: #13115. `harness_root_for` forks up to four `git rev-parse` probes. The
/// staleness pass behind `tm health` resolved it once per session record, so
/// N records in one workspace forked about 4N times, and the forks stalled the
/// daemon's socket handlers.
/// What: the caller owns the memo and passes it down for one pass, then drops
/// it. A `Default` memo has no static state, so a later pass probes afresh;
/// only [`HarnessRootMemo::across_passes`] reads `root_cache`. A `None` (a
/// failed probe) is memoized as `None` for the pass only, and the `dir`
/// fallback of [`harness_root`] is applied per call, so a failure reads
/// exactly as it did when every record probed for itself.
/// Test: `one_workspace_probes_git_once_per_pass_13115`,
/// `a_failed_probe_is_memoized_as_the_unmemoized_fallback_13115`,
/// `memoized_harness_dir_matches_harness_dir_in_a_repo_13115`,
/// `a_default_memo_probes_git_on_every_pass_13115`.
#[derive(Debug, Default)]
pub struct HarnessRootMemo {
    roots: HashMap<PathBuf, Option<PathBuf>>,
    across_passes: bool,
}

impl HarnessRootMemo {
    /// A memo that also reads and fills the process-wide `root_cache`.
    ///
    /// Why: #13115. Each managed session is a linked worktree with its own key,
    /// so the `tm health` staleness pass forked git for every session on every
    /// read. ONLY that read-only health pass may use this. A launch must not:
    /// a worktree path re-created as a different repository passes the cache's
    /// stat re-check, so a new session could read another project's manifest.
    /// What: a [`HarnessRootMemo`] whose per-pass misses consult `root_cache`
    /// before probing, and store a probed `Some` root there.
    /// Test: `harness_root_probes_once_across_passes_13115`,
    /// `a_removed_worktree_is_reprobed_not_answered_stale_13115`,
    /// `a_deleted_main_root_is_reprobed_13115`,
    /// `a_none_answer_is_not_cached_across_passes_13115`.
    pub fn across_passes() -> Self {
        Self {
            roots: HashMap::new(),
            across_passes: true,
        }
    }

    /// [`harness_root`] for `dir`, probing git at most once per `dir`.
    pub fn harness_root(&mut self, dir: &Path) -> PathBuf {
        let across_passes = self.across_passes;
        // #13115: one probe set per workspace per pass; an `across_passes`
        // memo also skips the probe while the checkout and root are on disk.
        self.roots
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                if !across_passes {
                    return harness_root_for(dir);
                }
                root_cache::get(dir).or_else(|| {
                    let root = harness_root_for(dir);
                    if let Some(root) = &root {
                        root_cache::put(dir, root);
                    }
                    root
                })
            })
            .clone()
            .unwrap_or_else(|| dir.to_path_buf())
    }

    /// [`framework_dir`] for `dir` through the memoized root.
    pub fn framework_dir(&mut self, dir: &Path) -> PathBuf {
        self.harness_root(dir).join(HARNESS_DIR).join(FRAMEWORK_DIR)
    }
}

/// Process-wide [`harness_root_for`] answers that outlive one pass (#13115).
///
/// Why: every managed session is a linked worktree with its own key, so a
/// per-pass memo still forked about three `git rev-parse` probes per session on
/// every `tm health` read. The answer only changes when the checkout changes.
/// What: a map from queried dir to root, consulted only by a memo built with
/// [`HarnessRootMemo::across_passes`]; every other caller probes uncached. Only a
/// `Some` answer for a dir holding `.git` is stored, so a `git init` is seen at
/// once. A hit is re-checked without a fork: `dir/.git` and the root must both
/// still exist, else the entry is evicted and the caller probes. The map is
/// cleared when it reaches [`root_cache::CAP`]. A poisoned lock is recovered:
/// the map holds only paths, and every hit is re-checked anyway.
/// Test: `harness_root_probes_once_across_passes_13115`,
/// `a_removed_worktree_is_reprobed_not_answered_stale_13115`,
/// `a_deleted_main_root_is_reprobed_13115`,
/// `a_none_answer_is_not_cached_across_passes_13115`.
mod root_cache {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

    /// Entry cap; the map is cleared rather than grown past it.
    pub(super) const CAP: usize = 1024;

    fn map() -> MutexGuard<'static, HashMap<PathBuf, PathBuf>> {
        static MAP: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();
        MAP.get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn holds_git(dir: &Path) -> bool {
        dir.join(".git").symlink_metadata().is_ok()
    }

    /// The cached root for `dir`, or `None` (evicting a stale entry).
    pub(super) fn get(dir: &Path) -> Option<PathBuf> {
        let root = map().get(dir)?.clone();
        if holds_git(dir) && root.symlink_metadata().is_ok() {
            return Some(root);
        }
        map().remove(dir);
        None
    }

    /// Store a probed root for `dir`; skipped when `dir` holds no `.git`.
    pub(super) fn put(dir: &Path, root: &Path) {
        if !holds_git(dir) {
            return;
        }
        let mut map = map();
        if map.len() >= CAP && !map.contains_key(dir) {
            map.clear();
        }
        map.insert(dir.to_path_buf(), root.to_path_buf());
    }
}

/// `<harness-root>/.trusty-mpm/framework`.
///
/// Why: the project-stable config layer — today the operator's `manifest.toml`
/// override. Deliberately NOT where per-session output lands.
/// What: [`harness_dir`] joined with [`FRAMEWORK_DIR`].
/// Test: `framework_dir_is_under_the_harness_dir`.
pub fn framework_dir(dir: &Path) -> PathBuf {
    harness_dir(dir).join(FRAMEWORK_DIR)
}

/// `<harness-root>/.trusty-mpm/sessions/<session_id>`.
///
/// Why: per-session output cannot collide with a concurrent session's by
/// construction, which is what retires the shared per-project compiled prompt.
/// What: [`harness_dir`] joined with [`SESSIONS_DIR`] and the session segment.
/// Test: `session_dir_is_per_session_under_the_harness_root`.
pub fn session_dir(dir: &Path, session_id: &str) -> PathBuf {
    harness_dir(dir).join(SESSIONS_DIR).join(session_id)
}

/// Resolve the `<session-id>` directory segment for this launch.
///
/// Why: the writers reach this seam with three different amounts of knowledge —
/// a managed spawn HAS the session id, an in-place relaunch runs inside a pane
/// that exports it, and a fresh in-place start has none yet. One resolver keeps
/// the three from picking different segments for the same session.
/// What: `explicit` when it is a usable segment, else
/// [`MANAGED_SESSION_ID_ENV`] from the process environment, else
/// [`UNMANAGED_SESSION_SCOPE`]. A candidate is usable only when it is a
/// non-empty run of `[A-Za-z0-9._-]` that is not `.` or `..` — the environment
/// is operator-writable and this value becomes a path component, so a `../`
/// escape must never reach [`session_dir`].
/// Test: exercised through [`session_scope_from`] —
/// `session_scope_prefers_the_explicit_id`,
/// `session_scope_reads_the_managed_env_var`,
/// `session_scope_falls_back_to_the_unmanaged_bucket`,
/// `session_scope_rejects_a_path_traversal_segment`.
pub fn session_scope(explicit: Option<&str>) -> String {
    let ambient = std::env::var(MANAGED_SESSION_ID_ENV).ok();
    session_scope_from(explicit, ambient.as_deref())
}

/// [`session_scope`] with the ambient managed id passed in.
///
/// Why: the resolution ORDER and the path-component validation are the parts
/// worth testing, and testing them through `std::env` would mean mutating
/// process-global state from a parallel test binary — the exact race this
/// split avoids. `session_scope` is then a two-line adapter with nothing left
/// to get wrong.
/// What: first usable of `explicit`, then `ambient`, else
/// [`UNMANAGED_SESSION_SCOPE`].
/// Test: `session_scope_prefers_the_explicit_id`,
/// `session_scope_reads_the_managed_env_var`,
/// `session_scope_falls_back_to_the_unmanaged_bucket`,
/// `session_scope_rejects_a_path_traversal_segment`.
pub fn session_scope_from(explicit: Option<&str>, ambient: Option<&str>) -> String {
    explicit
        .and_then(usable_scope)
        .or_else(|| ambient.and_then(usable_scope))
        .unwrap_or_else(|| UNMANAGED_SESSION_SCOPE.to_string())
}

/// Is `raw` safe to use as a single path component?
///
/// Why/What: see [`session_scope`]. Returns the owned segment when it is a
/// non-empty run of ASCII alphanumerics, `.`, `_` or `-` and is neither `.` nor
/// `..`; `None` otherwise.
/// Test: `session_scope_rejects_a_path_traversal_segment`.
fn usable_scope(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return None;
    }
    trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .then(|| trimmed.to_string())
}

/// One absolute path from a `git rev-parse` path selector, or why there is none.
///
/// Why: an empty stdout, a non-zero exit, or a missing `git` must all read as
/// "could not observe" rather than as a fact about `dir`. `--show-toplevel`
/// legitimately fails inside a bare repository, which is exactly why the caller
/// establishes bareness first.
/// What: `git -C <dir> rev-parse --path-format=absolute <selector>` through the
/// hardened [`git_command`].
/// Test: covered by every `harness_root_*` test.
fn git_rev_parse_path(dir: &Path, selector: &str) -> Result<PathBuf, String> {
    git_path(dir, &["rev-parse", "--path-format=absolute", selector])
}

/// The one path `git -C <dir> <args>` prints; an empty answer is an error.
fn git_path(dir: &Path, args: &[&str]) -> Result<PathBuf, String> {
    let stdout = git_stdout(dir, args)?;
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return Err(format!("`git {}` printed nothing", args.join(" ")));
    }
    Ok(PathBuf::from(trimmed))
}

/// Is `dir` inside a bare repository? An error when the probe is unobservable.
///
/// Why: bareness is what separates "no working tree owns this, so the
/// repository directory is the root" from "a working tree owns this". Anything
/// other than a clean `true`/`false` is an error, so a caller never guesses.
/// What: `git -C <dir> rev-parse --is-bare-repository` through [`git_command`].
/// Test: `harness_root_maps_a_base_clone_back_to_the_project`,
/// `harness_root_for_a_non_bare_repo_named_base_is_itself`.
fn git_is_bare(dir: &Path) -> Result<bool, String> {
    match git_stdout(dir, &["rev-parse", "--is-bare-repository"])?.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "`git rev-parse --is-bare-repository` printed `{other}`"
        )),
    }
}

/// A git probe's stdout, or why it failed.
///
/// What: [`crate::core::doctor_bounded::run_git_probe`], so every caller has a
/// budget; inside a doctor row a timeout makes the row `Unknown` (#12689).
/// Test: covered by every `harness_root_*` test, and
/// `a_hung_git_probe_is_unobserved_within_its_budget_12689`.
fn git_stdout(dir: &Path, args: &[&str]) -> Result<String, String> {
    // #13115: test seam; counts the probe and can force a git failure.
    #[cfg(test)]
    if probe_seam::observe() {
        return Err("git failed (test seam)".to_owned());
    }
    let failed = |why: &str| {
        format!(
            "`git {}` failed in {}: {why}",
            args.join(" "),
            dir.display()
        )
    };
    // #14436: test seam; the next probes fail as a killed probe would.
    #[cfg(test)]
    if probe_seam::take_timeout() {
        return Err(failed(
            &crate::core::bounded_proc::BoundedError::TimedOut.to_string(),
        ));
    }
    // #12689: no unbounded branch; a killed probe is an error, "not observed".
    let out = crate::core::doctor_bounded::run_git_probe(git_command(dir, args))
        .map_err(|e| failed(&e.to_string()))?;
    if !out.status.success() {
        return Err(failed(out.stderr.trim()));
    }
    Ok(out.stdout)
}

/// Test seam: a per-thread count of `git` probes, and a switch that makes them fail.
///
/// Why: #13115 needs "how many git forks did this pass make?" answered without
/// a `git` on `PATH` the test controls (`PATH` is process-global).
/// What: `observe` counts one probe and reports whether to fail it. Per-thread,
/// so a test that runs its pass on its own thread sees only its own probes.
/// Test: `one_workspace_probes_git_once_per_pass_13115`.
#[cfg(test)]
pub(crate) mod probe_seam {
    use std::cell::Cell;

    thread_local! {
        static COUNT: Cell<usize> = const { Cell::new(0) };
        static FAIL: Cell<bool> = const { Cell::new(false) };
        static TIMEOUTS: Cell<usize> = const { Cell::new(0) };
    }

    /// #14436: make the next `n` probes on this thread time out.
    pub(crate) fn time_out_next(n: usize) {
        TIMEOUTS.with(|t| t.set(n));
    }

    /// Whether this probe is one [`time_out_next`] asked to time out.
    pub(crate) fn take_timeout() -> bool {
        TIMEOUTS.with(|t| {
            let left = t.get();
            t.set(left.saturating_sub(1));
            left > 0
        })
    }

    pub(crate) fn observe() -> bool {
        COUNT.with(|c| c.set(c.get() + 1));
        FAIL.with(Cell::get)
    }

    /// Zero the count and set whether probes fail.
    pub(crate) fn reset(fail: bool) {
        COUNT.with(|c| c.set(0));
        FAIL.with(|f| f.set(fail));
    }

    /// Probes run on this thread since the last [`reset`].
    pub(crate) fn count() -> usize {
        COUNT.with(Cell::get)
    }
}

#[cfg(test)]
#[path = "harness_root_tests.rs"]
mod tests;
