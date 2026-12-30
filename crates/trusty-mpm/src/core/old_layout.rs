//! The notice for a project that still has the old `<project>/.base` layout.
//!
//! Why: tm once kept a bare clone at `<project>/.base` and the session
//! worktrees below it. tm no longer reads that clone, so its worktrees are in
//! no list and no cleanup. The user must learn that, and how to convert.
//! What: a file-system check ([`has_old_layout`]), a short text for every start
//! ([`notice`]), the steps `tm doctor` prints ([`convert_steps`]) and
//! the two places to look: around a directory ([`project_above`]) and over all
//! projects ([`projects_with_old_layout`]). Nothing here runs git or writes.
//! Test: this file's `tests` module.

use std::path::{Path, PathBuf};

use crate::core::harness_root::BASE_CLONE_DIRNAME;
use crate::session_manager::worktree_registry::is_bare_shaped;

/// Does `project` hold a git directory at `.base`?
///
/// Test: `the_old_layout_is_found_from_inside_and_from_the_root`,
/// `another_directory_named_base_is_not_the_old_layout`.
pub fn has_old_layout(project: &Path) -> bool {
    is_bare_shaped(&project.join(BASE_CLONE_DIRNAME))
}

/// The nearest of `dir` and its ancestors that has the old layout.
///
/// Test: `the_old_layout_is_found_from_inside_and_from_the_root`.
pub fn project_above(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|d| has_old_layout(d))
}

/// Every project with the old layout: `<repos_root>/<owner>/<repo>` and the
/// `adopted` checkouts, each once.
///
/// Test: `the_old_layout_is_found_from_inside_and_from_the_root`.
pub fn projects_with_old_layout(repos_root: &Path, adopted: &[PathBuf]) -> Vec<PathBuf> {
    let children = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect()
    };
    let mut found: Vec<PathBuf> = children(repos_root)
        .iter()
        .flat_map(|owner| children(owner))
        .chain(adopted.iter().cloned())
        .filter(|project| has_old_layout(project))
        .collect();
    found.sort();
    found.dedup();
    found
}

/// `path` as one word of a shell command.
fn quoted(path: &Path) -> String {
    let path = path.to_string_lossy();
    shlex::try_quote(&path).map_or_else(|_| path.to_string(), |q| q.into_owned())
}

/// What tm no longer does for `project`, and where the convert steps are.
///
/// Why: the owner ruled that support ends with a clear message and a way to
/// convert. The steps are too long to print at every start.
/// Test: `the_notice_is_short_and_says_where_the_steps_are`.
pub fn notice(project: &Path) -> String {
    let p = quoted(project);
    let base = quoted(&project.join(BASE_CLONE_DIRNAME));
    format!(
        "tm no longer supports the old layout with a bare clone at {base}.
tm deleted nothing, but no longer lists or cleans up that clone's worktrees.
Decommissioning a session there still removes its worktree after the usual checks.
To see the steps that convert the project: cd {p} && tm doctor"
    )
}

/// The steps that convert `project`, printed by `tm doctor`.
///
/// Why: followed literally, they must lose nothing. The first step matters: a
/// repository can hold a directory with that name as ordinary content, and
/// then no git command belongs in it.
/// What: seven steps. No step deletes or overwrites a file; the user first
/// moves secrets out, staged copies too, then finishes an operation git has not
/// finished, as that commits what is staged, and looks for secrets again, as git
/// may bring back changes it had set aside; a stash with secrets gets no branch;
/// the last step moves the old clone aside and tells its worktrees the new place.
/// Test: `the_steps_are_complete_and_delete_nothing`,
/// `the_steps_keep_the_users_files_and_open_work`.
pub fn convert_steps(project: &Path) -> String {
    let p = quoted(project);
    let base = quoted(&project.join(BASE_CLONE_DIRNAME));
    format!(
        "To convert the project, follow these steps in this order. If a command fails
and its step does not say why, stop there: nothing is lost so far.
Put quotes around a path that has spaces.
Until step 7 is done, do not run \"git add -A\" in {p}.

  1. Check that .base is tm's clone:
       git -C {p} ls-files .base
     If this prints file names, .base is content of the repository. Stop here,
     and run no git command inside .base. In every other case, go on only if you
     know that tm made this .base. One that came with an archive, a download or
     an interrupted pull can be somebody else's: then stop here too.

  2. Skip this step if {p} has a .git and this command succeeds:
       git -C {p} rev-parse --verify HEAD
     Otherwise make it a checkout:
       git --git-dir={base} config --get remote.origin.url
       git -C {p} init
       git -C {p} remote add origin <that url>
       git -C {p} fetch origin
       git -C {p} switch --no-overwrite-ignore <default branch>
     If you run the step again, \"remote origin already exists\" is fine: go on.
     If \"config --get\" prints no url, use these commands instead. The first one
     prints the default branch:
       git --git-dir={base} symbolic-ref --short HEAD
       git -C {p} init
       git -C {p} fetch {base} <default branch>:refs/remotes/from-clone/<default branch>
       git -C {p} switch --no-overwrite-ignore -c <default branch> from-clone/<default branch>
     If the last command says that files would be overwritten, move the files it
     names to a folder outside the project, run it again, and compare them.

  3. Save open work. List the old worktrees:
       git --git-dir={base} worktree list
     The line with \"(bare)\" is the clone. If there is no other line, go to 4.
     A line that ends in \"prunable\" has no folder. If you moved that folder
     yourself, tell the clone first, and treat it like the others:
       git --git-dir={base} worktree repair <present path>
     If not, run no command there and leave it out of step 7. If its line says
     \"(detached HEAD)\", keep its commit:
       git --git-dir={base} branch <new branch> <sha on that line>
     Stop the sessions in the worktrees (tm session stop). Do not decommission
     them: that removes the worktree. Then, in each worktree:
       git -C <worktree> status
     - Take secrets out of the worktree first of all. The commits below take every
       file git does not ignore, and finishing an operation commits what is staged.
       Staging a file made a copy of it inside git. That copy keeps a secret that
       you have since taken out of the file, even if the file is gone. Look at the
       staged copies as well as at the files:
         git -C <worktree> diff --cached
       Lines that start with \"+\" are what would be committed. Judge a binary file
       by its name. If this output names a file that holds a secret, here or in the
       folder, save the staged copy first, then unstage it:
         git -C <worktree> show ':<file>' > <new file outside the project>
         git -C <worktree> restore --staged <file>
       If \"show\" says \"not in the index\" or \"not at stage 0\", there is no staged
       copy to save: go on with \"restore\".
       Then, if a file in the folder holds a secret and git does not ignore it, move
       it out of the worktree, again under a new name.
       If git then lists the moved file as deleted, put its committed version back:
         git -C <worktree> restore <file>
     - If it names an unfinished rebase, merge or other operation, finish that
       next. Aborting it gives up the work you did in it. When it is finished, git
       may bring back changes it had set aside. Run the status command again and
       repeat the point about secrets before you stage or commit anything else.
       Then resolve what is still in conflict.
     - A repository inside the worktree that has no commit makes \"add -A\" fail.
       Move that folder out of the project first. Copy it back into the new
       worktree from where you moved it, after step 6.
     - Only if it says \"HEAD detached\" or \"Not currently on any branch\",
       make a branch with a new name:
         git -C <worktree> switch -c <new branch>
     - Commit what is staged, then the rest. If a commit only says that nothing
       is there to commit or was added to it, go on:
         git -C <worktree> commit -m \"staged work\"
         git -C <worktree> add -A
         git -C <worktree> commit -m \"open work\"
     - Run the status command again. Go on only when it names a branch and says
       \"working tree clean\", or lists only a repository inside the worktree.
     Ignored files, such as .env.local, and repositories inside a worktree are
     not in these commits. If you have any, step 6 copies them.

  4. Turn stashes into branches. List them:
       git --git-dir={base} for-each-ref refs/stash
     If this prints nothing, there are no stashes: go to 5.
       git --git-dir={base} log -g --format='%gd %gs' refs/stash --
     For each number <n> in that list, look at the file names first:
       git --git-dir={base} --work-tree={base} stash show --include-untracked --name-only 'stash@{{<n>}}'
     If one of the files holds secrets, make no branch from that stash. It stays in
     the clone, which step 7 keeps. Take its other files out by hand:
       git --git-dir={base} show 'stash@{{<n>}}:<file>' > <file outside the project>
     For each of the other numbers:
       git --git-dir={base} branch stash-<n> 'stash@{{<n>}}'
     If stash-<n> is taken, use another name.

  5. Bring all branches into the project, as from-base/<branch>:
       git -C {p} fetch {base} 'refs/heads/*:refs/heads/from-base/*'
     Both of these must list the same branches:
       git --git-dir={base} branch
       git -C {p} branch --list 'from-base/*'

  6. For each branch you still work on, make a new worktree. <new dir> must not
     exist yet. If the project already has <branch>, choose another name for it:
       git -C {p} worktree add -b <branch> {p}/.worktrees/<new dir> from-base/<branch>
     If it fails because the folder exists, use another folder name. If it then
     says that <branch> exists, a failed attempt can leave the branch behind:
     add the worktree without -b, but only if you did not have that branch before:
       git -C {p} worktree add {p}/.worktrees/<new dir> <branch>
     Copy ignored files and inner repositories from the old worktree by hand.
     If step 2 found no url, or the project has no remote named origin, there is
     nothing to push: go to 7. Otherwise push the first time with:
       git -C {p}/.worktrees/<new dir> push -u origin HEAD

  7. Make a new, empty folder outside the project and move the clone there:
       mv {base} <new folder>/.base
     Tell the clone where its worktrees are now. Those that were inside .base
     moved with it; the others are where they were:
       git --git-dir=<new folder>/.base worktree repair <old worktree> <old worktree> ...
     Skip that command if step 3 listed no worktree. Keep the folder until you
     have checked everything: git notes, tags on commits of no branch, and
     stashes you made no branch from are only there."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The files that make `project/.base` look like a git directory.
    fn old_layout(project: &Path) {
        let base = project.join(".base");
        for dir in ["objects", "refs"] {
            std::fs::create_dir_all(base.join(dir)).expect("mkdir");
        }
        std::fs::write(base.join("HEAD"), "ref: refs/heads/main\n").expect("write");
    }

    #[test]
    fn the_old_layout_is_found_from_inside_and_from_the_root() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let project = tmp.path().join("owner").join("repo");
        old_layout(&project);
        std::fs::create_dir_all(tmp.path().join("owner").join("other")).expect("mkdir");
        let inside = project.join(".base").join(".worktrees").join("s1");
        std::fs::create_dir_all(&inside).expect("mkdir");

        assert_eq!(project_above(&inside), Some(project.as_path()));
        assert_eq!(project_above(&project), Some(project.as_path()));
        assert_eq!(project_above(tmp.path()), None);
        let elsewhere = tempfile::tempdir().expect("tempdir");
        for (root, adopted) in [
            (tmp.path(), vec![]),
            (tmp.path(), vec![project.clone()]),
            (elsewhere.path(), vec![project.clone()]),
        ] {
            assert_eq!(
                projects_with_old_layout(root, &adopted),
                vec![project.clone()],
                "{adopted:?}"
            );
        }
    }

    #[test]
    fn another_directory_named_base_is_not_the_old_layout() {
        let tmp = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(tmp.path().join(".base").join("refs")).expect("mkdir");
        assert!(!has_old_layout(tmp.path()));
        // An ordinary checkout that is only called `.base`.
        old_layout(tmp.path());
        std::fs::create_dir_all(tmp.path().join(".base").join(".git")).expect("mkdir");
        assert!(!has_old_layout(tmp.path()));
    }

    #[test]
    fn the_notice_is_short_and_says_where_the_steps_are() {
        let text = notice(Path::new("/w/my project"));
        assert!(text.contains("no longer supports"), "{text}");
        assert!(text.contains("deleted nothing"), "{text}");
        assert!(text.contains("still removes its worktree"), "{text}");
        assert!(text.contains("cd '/w/my project' && tm doctor"), "{text}");
        assert!(text.lines().count() <= 4, "{text}");
    }

    /// Each text guards one way the steps could lose or strand work; `before`
    /// must come first.
    #[test]
    fn the_steps_keep_the_users_files_and_open_work() {
        let text = convert_steps(Path::new("/w/p"));
        let at = |part: &str| {
            text.find(part)
                .unwrap_or_else(|| panic!("missing {part}: {text}"))
        };
        for (before, after) in [
            // An ignored file of the user is not overwritten.
            ("init", "switch --no-overwrite-ignore"),
            // A checkout without a commit does not count as one.
            ("rev-parse --verify HEAD", "init"),
            // A clone without an origin still gives the project a checkout.
            (
                "symbolic-ref --short HEAD",
                "-c <default branch> from-clone/",
            ),
            // A secret is taken out before an unfinished operation is finished,
            // which commits what is staged.
            ("Take secrets out", "restore --staged <file>"),
            // The staged copy is looked at, not only the file, and is saved
            // before unstaging drops it.
            ("Take secrets out", "<worktree> diff --cached"),
            ("<worktree> diff --cached", "show ':<file>' > <new file"),
            ("show ':<file>' > <new file", "restore --staged <file>"),
            ("restore --staged <file>", "again under a new name"),
            ("restore --staged <file>", "names an unfinished"),
            ("names an unfinished", "switch -c <new branch>"),
            // Finishing may bring set-aside changes back, staged ones too.
            ("names an unfinished", "repeat the point about secrets"),
            ("repeat the point about secrets", "has no commit makes"),
            (
                "repeat the point about secrets",
                "commit -m \"staged work\"",
            ),
            // A stash with secrets does not become a branch.
            ("make no branch from that stash", "branch stash-<n>"),
            // An inner repository comes back only after the new worktree.
            ("Move that folder out of the project", "after step 6"),
            // A staged secret leaves the index before any commit.
            ("restore --staged <file>", "commit -m \"staged work\""),
            ("has no commit makes", "add -A\n"),
            // Stopping a session keeps its worktree.
            ("Do not decommission", "git -C <worktree> status"),
            // No commit lands on a detached HEAD.
            ("finish that", "switch -c <new branch>"),
            ("switch -c <new branch>", "commit -m \"staged work\""),
            // A staged version is committed before the rest replaces it.
            ("commit -m \"staged work\"", "add -A\n"),
            ("commit -m \"open work\"", "working tree clean"),
            // Stashes are looked up without a work tree, and before the fetch.
            ("for-each-ref refs/stash", "log -g"),
            ("branch stash-<n>", "refs/heads/from-base/*"),
            // The new branch has its own name and its first push names it.
            ("worktree add -b <branch>", "push -u origin HEAD"),
            // The old worktrees work again after the move.
            ("mv /w/p/.base", "<new folder>/.base worktree repair"),
        ] {
            assert!(at(before) < at(after), "{before} / {after}: {text}");
        }
        assert!(!text.contains("stash list"), "{text}");
        // What a user without stashes, detached trees or ignored files skips.
        for skip in [
            "there are no stashes: go to 5",
            "Only if it says \"HEAD detached\" or \"Not currently on any branch\"",
            "go on only if you\n     know that tm made this .base",
            "ends in \"prunable\" has no folder",
            "branch <new branch> <sha on that line>",
            "If stash-<n> is taken, use another name",
            "If you have any, step 6 copies them",
            // What stops a user in step 6.
            "If the project already has <branch>, choose another name",
            "a failed attempt can leave the branch behind",
            "If step 2 found no url",
            "Put quotes around a path that has spaces",
            // What a conflicted file or one staged as deleted answers.
            "\"not in the index\" or \"not at stage 0\"",
        ] {
            at(skip);
        }
    }

    #[test]
    fn the_steps_are_complete_and_delete_nothing() {
        let text = convert_steps(Path::new("/w/my project"));
        for step in 1..=7 {
            assert!(
                text.contains(&format!("\n  {step}. ")),
                "step {step}: {text}"
            );
        }
        assert!(text.contains("git -C '/w/my project' ls-files .base"));
        assert!(text.contains("'stash@{<n>}'"), "{text}");
        for word in ["rm ", "worktree remove", "branch -D", "reset", "prune"] {
            assert!(!text.contains(word), "{word}: {text}");
        }
    }
}
