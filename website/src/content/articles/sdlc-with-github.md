---
title: 'SDLC with GitHub'
slug: sdlc-with-github
summary: 'Take one GitHub issue through a branch, a pull request, a review and a merge, with trusty-mpm and its agents doing the work.'
kind: tutorial
status: draft
order: 3
---

The steps below were checked by hand on macOS at tm 1.16.2. Where a step hits a known tm bug, the step says so and links [issue 13251](https://github.com/bobmatnyc/trusty-tools/issues/13251).

## Before You Start

You need:

- trusty-tools installed. See [Install trusty-tools](install-trusty-tools).
- A project set up and its first session started. See [Set up a project](set-up-a-project).
- The `gh` command signed in to GitHub. Run `gh auth status` to check.
- A GitHub repository you can push to. This tutorial uses `your-org/notes-app`. Replace it with your own repository.

Two kinds of step appear below. A command goes in your terminal. A prompt goes to the PM, the agent that runs your session, in plain language.

tm clones the repository into its managed projects folder. This tutorial calls that folder `~/projects/notes-app`. Run the commands marked "in the clone" from there.

The cycle has six steps: file an issue, start a session, have the PM resolve the issue, review the pull request, merge it, and check the clean-up.

## 1. File the Issue

```bash
export REPO="${REPO:-your-org/notes-app}"   # your GitHub owner/repo
ISSUE_URL=$(gh issue create --repo "$REPO" --title "Add a search box to the notes list" --body "Typing in the box filters the list by title. Matching ignores case.")
ISSUE=${ISSUE_URL##*/}
echo "$ISSUE_URL"
```

The first line sets `REPO` to your repository; later steps pass it as `"$REPO"`. Replace `your-org/notes-app` with your own, or export `REPO` before you start. `gh issue create` files the issue on GitHub and prints its URL. The number at the end of the URL is the issue number. The command stores it in the shell variable `ISSUE`, and later steps use `$ISSUE`. Run the steps in one shell session so the variables carry over.

The outputs shown on this page are from a hand run in which the issue was 1 and the pull request was 2. Your numbers differ.

What you see

```text
https://github.com/your-org/notes-app/issues/1
```

## 2. Start a Session on the Repository

Run by hand on macOS at tm 1.16.2; transcript below.

<!-- tutorial-skip: hand-run on macOS, transcript below -->
```bash
tm run "$REPO"
```

`tm run <owner>/<repo>` clones the repository into tm's managed projects folder, or reuses the clone that is already there. It then starts a session in tmux named `tm-<repo>`, here `tm-notes-app`.

What you see

```text
tm: cloned https://github.com/your-org/notes-app → ~/projects/notes-app
```

Claude Code starts and shows the Trusty MPM banner with the project, the workspace and the running services.

If you run `tm run` from inside another tmux client, tm does not move your terminal. It prints this instead:

```text
tm: session 'tm-notes-app' is ready, but tm could not verify it is safe to move this terminal's client — refusing to guess (issue #2678: an unverified switch-client can silently retarget an unrelated terminal).
tm: attach from a fresh shell (outside any tmux client) with: tmux attach-session -t '=tm-notes-app'
```

Run the `tmux attach-session` command it prints from a fresh shell.

## 3. Have the PM Resolve the Issue

Send the PM a prompt. From any directory, address the session by name:

<!-- tutorial-skip: hand-run on macOS, transcript below -->
```bash
tm sessions run tm-notes-app "Resolve issue #$ISSUE. Branch from main, implement it with tests, and open a pull request that references the issue."
```

`tm sessions run` takes the session name. The short id that `tm sessions list` shows is not accepted, and `tm sessions send` reports `managed session tm-notes-app not found`. You can also type the same prompt into the attached Claude Code session.

The PM does not write the change itself. It hands the work to agents. In the run, a `javascript-engineer` agent wrote the code and six tests on a branch named `feat/1-notes-search`. A `security` agent scanned the branch diff for credentials. The `version-control` agent then pushed the branch and opened the pull request.

The pull request body in the run says `Refs #1`, so merging it does not close the issue before you have checked the result. To close the issue with the merge, ask the PM for that in the prompt.

What you see

The PM reports each hand-off in the session. At the end it names the pull request:

```text
Pull request #2 is open against main from feat/1-notes-search. It references
#1 with no auto-closing keyword, so #1 stays open. Nothing is merged.
```

<!-- tutorial-setup: stand-in for the tm install; links the host tm, named by --set-env TM_HOST_BIN, into the sandbox -->
```bash
: "${TM_HOST_BIN:?is unset; pass --set-env TM_HOST_BIN=<path to the host tm binary>}"
test -x "$TM_HOST_BIN" || { echo "TM_HOST_BIN=$TM_HOST_BIN is not an executable file" >&2; exit 1; }
mkdir -p "$HOME/.cargo/bin"
ln -sfn "$TM_HOST_BIN" "$HOME/.cargo/bin/tm"
tm --version
```

<!-- tutorial-setup: stand-in for the reader's running tm daemon; starts an isolated one with the launcher named by --set-env TM_SANDBOX_LAUNCHER -->
```bash
: "${TM_SANDBOX_LAUNCHER:?is unset; pass --set-env TM_SANDBOX_LAUNCHER=<path to scripts/sandbox_daemon.sh>}"
test -x "$TM_SANDBOX_LAUNCHER" || { echo "TM_SANDBOX_LAUNCHER=$TM_SANDBOX_LAUNCHER is not an executable file" >&2; exit 1; }
TM_SANDBOX_DIR="$XDG_RUNTIME_DIR/tmd"
mkdir -p "$TM_SANDBOX_DIR"
"$TM_SANDBOX_LAUNCHER" --dir "$TM_SANDBOX_DIR" --bin "$HOME/.cargo/bin/tm" > "$XDG_RUNTIME_DIR/tmd.log" 2>&1 < /dev/null &
TM_SANDBOX_LAUNCHER_PID=$!
tm_sandbox_stop() {
  test -e "$TM_SANDBOX_DIR/daemon.pid" || return 0
  kill -TERM "$(cat "$TM_SANDBOX_DIR/daemon.pid")"
  for _ in $(seq 1 16); do kill -0 "$TM_SANDBOX_LAUNCHER_PID" 2>/dev/null || break; sleep 0.5; done
}
tm_sandbox_prev_trap=$(trap -p EXIT)
tm_sandbox_prev_trap=${tm_sandbox_prev_trap#"trap -- "}
tm_sandbox_prev_trap=${tm_sandbox_prev_trap%" EXIT"}
eval "trap -- 'tm_sandbox_stop || true; '${tm_sandbox_prev_trap:-''} EXIT"
export TRUSTY_SANDBOX=1 TRUSTY_DATA_DIR_OVERRIDE="$TM_SANDBOX_DIR/data" TRUSTY_MPM_SOCKET="$TM_SANDBOX_DIR/data/trusty-mpm/trusty-mpm.sock"
for _ in $(seq 1 120); do
  test -S "$TRUSTY_MPM_SOCKET" && break
  kill -0 "$TM_SANDBOX_LAUNCHER_PID" 2>/dev/null || break
  sleep 0.5
done
test -S "$TRUSTY_MPM_SOCKET" || { cat "$XDG_RUNTIME_DIR/tmd.log" >&2; exit 1; }
echo "sandbox tm daemon pid $(cat "$TM_SANDBOX_DIR/daemon.pid"), launcher pid $TM_SANDBOX_LAUNCHER_PID"
```

<!-- tutorial-setup: stand-in for the clone, branch and commit the PM makes in steps 2-3 -->
```bash
gh auth setup-git
gh repo clone "$REPO" ~/projects/notes-app
cd ~/projects/notes-app
git config user.name "Tutorial Sandbox"
git config user.email "tutorial-sandbox@users.noreply.github.com"
git switch -c "feat/$ISSUE-notes-search"
printf 'Search box stand-in for issue #%s.\n' "$ISSUE" > "notes-search-$ISSUE.md"
git add "notes-search-$ISSUE.md"
git commit -m "feat: add a search box to the notes list"
git push -u origin "feat/$ISSUE-notes-search"
```

<!-- tutorial-setup: stand-in for the pull request the PM opens in step 3 -->
```bash
gh label create trusty-mpm --repo "$REPO" --force
printf 'Sandbox stand-in for the pull request the PM opens in step 3.\n\n%s\n' "🤖🤖🤖 Generated with trusty-mpm — https://github.com/bobmatnyc/trusty-tools" > "$TMPDIR/pr-body.md"
tm pr open --repo "$REPO" --title "feat: add a search box to the notes list" --body-file "$TMPDIR/pr-body.md" --issue "$ISSUE" --minimal --session tutorial
```

The PM opened the pull request from the clone, which still has the pull request branch checked out. Go to the clone and keep the number of that branch's pull request in `PR`. Use the path that `tm run` printed in step 2. The remaining steps run in the clone:

```bash
cd ~/projects/notes-app
PR=$(gh pr view --json number --jq .number)
echo "$PR"
```

`gh pr view` with no pull request argument reads the pull request whose head is the current branch, so other open pull requests on the repository do not matter.

To see the session from another terminal, run this in the clone:

```bash
tm sessions list
```

```text
<short-id> Starting ~/projects/notes-app
```

`tm sessions list` shows the sessions of the project in the current directory. The other session commands do not work for this session yet. `tm sessions ls` does not list it, and `tm sessions activity` answers `400 Bad Request: invalid session id`, for the name and for the short id alike. To follow the work, attach with `tmux attach-session -t '=tm-notes-app'`.

Transcript of steps 2 and 3, run by hand on macOS at tm 1.16.2 (paths, account and session names shortened):

```text
$ tm run your-org/notes-app
tm: cloned https://github.com/your-org/notes-app → ~/projects/notes-app
╭──── Trusty MPM v1.16.2 ──────────────────────────────────────────────────────╮
tm: session 'tm-notes-app' is ready, but tm could not verify it is safe to move this terminal's client — refusing to guess (issue #2678: an unverified switch-client can silently retarget an unrelated terminal).
$ tm sessions send tm-notes-app "Resolve issue #1. ..."
Error: managed session tm-notes-app not found
$ tm sessions run tm-notes-app "Resolve issue #1. Branch from main, implement it with tests, and open a pull request that references the issue."
 ▐▛███▛█   Claude Code v2.1.341
 ▝▝   ▝▝   ~/projects/notes-app
❯ Resolve issue #1. Branch from main, implement it with tests, and open a pull
  request that references the issue.
$ tm sessions list
<short-id> Starting ~/projects/notes-app
```

## 3a. Resolve an Issue in One Command

You can skip the prompt in step 3. This command takes the issue number from step 1. Run it in the clone. Outside a git checkout it stops with `issue #3 could not be resolved via gh`.

<!-- tutorial-exit: 1 -->
```bash
tm ticket "$ISSUE" -m "Starting work on the note count."
```

`tm ticket` checks the issue on GitHub, derives a branch name of the form `<type>/<issue number>-<slug>` from the issue title and labels, and posts each `-m` value as a comment on the issue. You can repeat the flag.

What you see

```text
validated issue #3 via gh: Show a note count above the list
posted note as comment on #3
ticket branch: feat/3-show-a-note-count-above-the-list
Error: 500 Internal Server Error: repo_url "https://github.com/your-org/notes-app" is not an existing local directory. trusty-mpm no longer clones a repository or creates a worktree for a session (ADR-0055): the only supported form is an ABSOLUTE path to a directory that already exists on the daemon host. Clone the repository yourself, then pass that path — e.g. `git clone <url> <dir>` followed by `tm session new <dir>`.
```

In 1.16.2 the session does not start for a repository that tm cloned from a URL. The validation, the comment and the branch name work. This is a known bug, tracked in [issue 13251](https://github.com/bobmatnyc/trusty-tools/issues/13251). Until it is fixed, use the prompt in step 3.

## 4. Review the Pull Request

First, wait for the checks on the pull request to settle:

<!-- tutorial-exit: 75 -->
```bash
tm wait --for check --pr "$PR" --repo "$REPO"
```

`tm wait` exits with `0` when the checks have settled. It exits with `75` while they are still pending, and prints the command to run again:

```text
tm-wait status=pending for=check elapsed=100 remaining=1700 polls=5 detail="no checks reported yet — an empty rollup is not settled (pass --allow-empty-checks for a PR that runs none)" note="the 100s slice ended before the 1800s --timeout; this is not a timeout or a failure, 1700s of the budget remain. Re-run the command in rerun= (or pass --slice <n>, up to 500)" rerun="tm wait --for check --pr 2 --repo your-org/notes-app --timeout 1800 --slice 100"
```

A repository with no CI never reports a check, so `tm wait` stays pending. For such a repository, pass `--allow-empty-checks`:

```bash
tm wait --for check --pr "$PR" --repo "$REPO" --allow-empty-checks
```

```text
tm-wait status=met for=check elapsed=108 remaining=1692 polls=6 detail="no checks reported; --allow-empty-checks was passed"
```

Then read the pull request:

```bash
gh pr view "$PR" --repo "$REPO"
```

```bash
gh pr diff "$PR" --repo "$REPO"
```

<!-- tutorial-exit: 1 -->
```bash
gh pr checks "$PR" --repo "$REPO"
```

`gh pr view` shows the title, the body and the status. `gh pr diff` shows the change. `gh pr checks` lists each check and its result. For a repository with no CI it prints this and exits with `1`:

```text
no checks reported on the 'feat/1-notes-search' branch
```

The start of the `gh pr view` output:

```text
title:	feat: add case-insensitive title search to notes list
state:	OPEN
author:	your-login
number:	2
url:	https://github.com/your-org/notes-app/pull/2
additions:	154
deletions:	0
auto-merge:	disabled
--
Adds a search box that filters the notes list by title, case-insensitive.

Refs [#1](https://github.com/your-org/notes-app/issues/1)

Tests: `node --test`, 6 of 6 pass. The page itself was not exercised in a browser.
```

For a second opinion, ask the PM for a review by the `code-critic` agent. This is a prompt. Send it with `tm sessions run`:

<!-- tutorial-skip: needs the live PM session -->
```bash
tm sessions run tm-notes-app "Have the code-critic agent review pull request #$PR and post its verdict as a comment."
```

`code-critic` posts a line of the form `## Verdict: APPROVE`, `## Verdict: WARN` or `## Verdict: BLOCK`. Step 5 relies on this line.

You cannot approve or request changes on your own pull request. If the PM opened it under your GitHub login, `gh pr review` fails:

```text
failed to create review: GraphQL: Review Can not request changes on your own pull request (addPullRequestReview)
failed to create review: GraphQL: Review Can not approve your own pull request (addPullRequestReview)
```

A second reviewer, signed in under another login, uses these commands:

<!-- tutorial-exit: 1 -->
```bash
gh pr review "$PR" --repo "$REPO" --request-changes --body "The search should ignore case."
```

<!-- tutorial-exit: 1 -->
```bash
gh pr review "$PR" --repo "$REPO" --approve
```

When a reviewer asks for changes, give the PM a prompt to act on them:

```text
Address the review comments on the pull request and push the fix.
```

## 5. Merge the Pull Request

`tm pr queue-check` is meant to report whether the pull request is mergeable. On a repository whose `main` branch has no branch protection, it fails with exit code `2`:

```text
tm pr: `gh api repos/your-org/notes-app/branches/main/protection --jq .required_status_checks.contexts[]` failed: gh: Branch not protected (HTTP 404)
```

This is a known bug, tracked in [issue 13251](https://github.com/bobmatnyc/trusty-tools/issues/13251). Skip the command on such a repository. `tm pr merge` runs its own checks.

Merge the pull request:

<!-- tutorial-exit: 1 -->
```bash
tm pr merge "$PR" --repo "$REPO"
```

`tm pr merge` squash-merges the pull request. The body of the pull request becomes the commit message. It deletes the branch and cleans up after the merge. The command refuses, prints a one-line reason and exits non-zero when:

- the pull request is a draft or carries a `do-not-merge` label;
- a reviewer has requested changes;
- the pull request has merge conflicts;
- a `code-critic` `BLOCK` verdict on the current head commit has no later `APPROVE` or `WARN`;
- no check has registered yet, or a required check is still running or has failed.

A body that misses a field of the nine-field contract is reported but does not stop the merge. A branch that is only behind `main` is not a reason to refuse.

The repository in the run had no CI, so the first merge was refused:

```text
tm pr merge: refusing to merge #2 — no checks have registered yet — a merge now would land unchecked, and only `--auto` can wait for a required check (#8614); re-run `tm pr merge 2` once CI registers, or pass `--allow-no-checks` for a repo with no CI; `gh pr merge` was not called
```

Before the merge, take the clone off the pull request branch. `tm pr merge` cleans up right after the merge, and that clean-up keeps a branch that a checkout still holds and exits `1`. This is a known bug, tracked in [issue 13251](https://github.com/bobmatnyc/trusty-tools/issues/13251):

```bash
git switch --detach
```

```text
HEAD is now at b95ccca feat: add case-insensitive title search to notes list
```

Pass `--allow-no-checks` for a repository with no CI:

```bash
tm pr merge "$PR" --repo "$REPO" --allow-no-checks
```

```text
squash-merged #2 (feat/1-notes-search)
```

The merge happens on GitHub. Run the command in the clone. Outside a git checkout, the clean-up that follows the merge stops with `tm pr: not inside a git checkout` and exit code `2`, although the pull request is already merged. This is a known bug, tracked in [issue 13251](https://github.com/bobmatnyc/trusty-tools/issues/13251). Step 6 finishes the clean-up.

If checks are still running and you want the merge to happen when they pass, queue it instead:

<!-- tutorial-exit: 1 -->
```bash
tm pr merge "$PR" --repo "$REPO" --auto
```

`--auto` arms GitHub auto-merge. Only this mode waits for a running check. On a pull request that is already merged, as in the run, it refuses with `the PR is already MERGED — nothing to merge`.

Use `tm pr merge`, not `gh pr merge`. The raw `gh` command skips every refusal above, including the `code-critic` verdict.

## 6. Check the Clean-Up

`tm pr cleanup` confirms that the pull request is merged, then removes its remote branch, its worktrees, its local branches and any session claim, and finally prunes stale worktree entries. It must run in the clone. Outside a git checkout it stops with `tm pr: not inside a git checkout`.

The clone was taken off the pull request branch before the merge, so the merge already cleaned up. A dry run in the clone finds nothing left to do:

```bash
tm pr cleanup "$PR" --repo "$REPO" --dry-run
```

```text
pr: ok — #2 is MERGED (head feat/1-notes-search at b95cccab, merge commit 3b6e2c680dd691a9967c8ae72ecf03b4898f9bab)
remote-branch: ok — origin/feat/1-notes-search is already gone
worktree: ok — no worktree holds feat/1-notes-search
local-branch: ok — no local branch left to delete
prune: ok — would run `git worktree prune` and `git fetch --prune origin`
```

If the clone still holds the branch, the dry run reports `FAILED` for the remote branch, the worktree and the local branch. Run `git switch --detach` in the clone, then run the clean-up:

```bash
tm pr cleanup "$PR" --repo "$REPO"
```

```text
pr: ok — #2 is MERGED (head feat/1-notes-search at b95cccab, merge commit 3b6e2c680dd691a9967c8ae72ecf03b4898f9bab)
remote-branch: ok — origin/feat/1-notes-search is already gone
worktree: ok — no worktree holds feat/1-notes-search
local-branch: ok — no local branch left to delete
prune: ok — pruned worktree records and fetched with --prune
```

`git branch -a` then shows only `main` and `origin/main`.

`tm worktrees` is meant to list every worktree tm knows about. In 1.16.2 it hangs, in the clone and outside it, so do not use it. This is a known bug, tracked in [issue 13251](https://github.com/bobmatnyc/trusty-tools/issues/13251). Use `git worktree list` in the clone instead.

When you finish, stop the session by name. The short id is not accepted:

<!-- tutorial-skip: needs the live PM session -->
```bash
tm sessions stop tm-notes-app
```

```text
stopped tm-notes-app
```

## Take Issues From a Label

To have tm pick up issues without a prompt, label them for the board and let a watcher dispatch them. The watcher polls once, or keeps polling:

```bash
tm watch poll "$REPO" --dry-run
```

```text
tm watch poll: 0 issue(s) on your-org/notes-app carry label `tm-agent` (dry-run)
tm watch poll: done — 0 dispatched, 0 considered
```

`tm watch poll` lists the open issues that carry the routing label, which is `tm-agent` by default. Pass the full `owner/repo`. A bare project name fails with `could not resolve project`, unless `watch.repo` is set in the tm config. With `--dry-run` the command reports what it would dispatch and starts nothing. Change the label with `--label`. Without `--dry-run` and `--execute`, the command only lists. With `--execute`, it dispatches each issue to a managed session, the way `tm ticket` does. The run did not use `--execute`. `tm watch listen` repeats the poll on an interval.

<!-- tutorial-setup: stand-in teardown; stops the sandbox tm daemon by the pid its launcher recorded and checks the launcher's own teardown; the EXIT trap does the same if a step fails -->
```bash
tm_sandbox_stop
wait "$TM_SANDBOX_LAUNCHER_PID"
test ! -e "$TM_SANDBOX_DIR/daemon.pid"
```

Next: [All tutorials](/tutorials)
