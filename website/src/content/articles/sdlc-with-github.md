---
title: 'SDLC with GitHub'
slug: sdlc-with-github
summary: 'Take one GitHub issue through a branch, a pull request, a review and a merge, with trusty-mpm and its agents doing the work.'
kind: tutorial
status: draft
order: 3
---

Checked on tm 1.16.2 on macOS with Apple Silicon. The commands were checked against their `--help` output. They were not run end to end.

## Before You Start

You need:

- trusty-tools installed. See [Install trusty-tools](install-trusty-tools).
- A project set up and its first session started. See [Set up a project](set-up-a-project).
- The `gh` command signed in to GitHub. Run `gh auth status` to check.
- A GitHub repository you can push to. This tutorial uses `your-org/notes-app`. Replace it with your own repository.

Two kinds of step appear below. A command goes in your terminal. A prompt goes to the PM, the agent that runs your session, in plain language. Prompts are marked as such, and no command runs them for you.

The cycle has six steps: file an issue, start a session, have the PM resolve the issue, review the pull request, merge it, and check the clean-up.

## 1. File the Issue

```bash
gh issue create --repo your-org/notes-app --title "Add a search box to the notes list" --body "Typing in the box filters the list by title. Matching ignores case."
```

`gh issue create` files the issue on GitHub and prints its URL. The number at the end of the URL is the issue number. This tutorial uses `12`.

What you see

```text
https://github.com/your-org/notes-app/issues/12
```

## 2. Start a Session on the Repository

```bash
tm run your-org/notes-app
```

`tm run <owner>/<repo>` clones the repository into tm's managed projects folder, or reuses the clone that is already there. It then starts a session in tmux, the same way `tm launch` does. If you already set up the project in the last tutorial, you can attach to that session instead with `tm attach` and the project path.

What you see

Claude Code opens in the project, with the PM ready for your first prompt.

## 3. Have the PM Resolve the Issue

In the Claude Code session, give the PM a prompt:

```text
Resolve issue #12. Branch from main, implement it with tests, and open a pull request that references the issue.
```

The PM does not write the change itself. It hands the work to agents: an engineer agent writes the code and the tests, and the `version-control` agent handles the branch, the push and the pull request. Each agent works in its own git worktree, so your own checkout stays untouched.

The pull request is opened with `tm pr open`. That command checks the body of the pull request before it calls GitHub, and it refuses and names the failed check if the body is incomplete. It writes `Refs #12` in the body, so merging the pull request does not close the issue before you have checked the result. To close the issue with the merge, ask the PM for that in the prompt: tm then uses `--closes`, which writes `Closes #12`.

What you see

The PM reports each hand-off in the session. At the end it names the pull request, for example `#14`.

To follow the work from another terminal, list the sessions and read the activity of one:

```bash
tm sessions ls
```

```bash
tm sessions activity <ID>
```

`<ID>` is a session id or name from the list.

What you see

`tm sessions ls` prints one row per session. `tm sessions activity` prints the recent activity of the session you name.

## 3a. Resolve an Issue in One Command

You can skip the prompt in step 3. This one command takes an issue number:

```bash
tm ticket 12
```

`tm ticket` checks the issue on GitHub, derives a branch name of the form `<type>/<issue number>-<slug>` from the issue title and labels, and starts a managed session in an isolated worktree. The task of that session is "address issue #12". The agent then implements the change and opens the pull request.

To add a note to the issue as a comment, pass `-m`. You can repeat the flag:

```bash
tm ticket 12 -m "Starting work on the search box."
```

What you see

A session starts for the issue.

## 4. Review the Pull Request

First, wait for the checks on the pull request to settle:

```bash
tm wait --for check --pr 14 --repo your-org/notes-app
```

`tm wait` exits with `0` when the checks have settled. It exits with `75` while they are still pending. In that case, run the same command again.

Then read the pull request:

```bash
gh pr view 14 --repo your-org/notes-app
```

```bash
gh pr diff 14 --repo your-org/notes-app
```

```bash
gh pr checks 14 --repo your-org/notes-app
```

`gh pr view` shows the title, the body and the status. `gh pr diff` shows the change. `gh pr checks` lists each check and its result.

For a second opinion, ask the PM for a review by the `code-critic` agent. This is a prompt:

```text
Have the code-critic agent review pull request #14 and post its verdict as a comment.
```

`code-critic` posts a line of the form `## Verdict: APPROVE`, `## Verdict: WARN` or `## Verdict: BLOCK`. Step 5 relies on this line.

To post your own review, use `gh pr review`. To ask for changes:

```bash
gh pr review 14 --repo your-org/notes-app --request-changes --body "The search should ignore case."
```

To approve:

```bash
gh pr review 14 --repo your-org/notes-app --approve
```

When you ask for changes, give the PM a prompt to act on them:

```text
Address the review comments on pull request #14 and push the fix.
```

What you see

`gh pr checks` prints one line per check. `gh pr view` and `gh pr diff` print the pull request and its change.

## 5. Merge the Pull Request

Check whether the pull request is mergeable:

```bash
tm pr queue-check 14 --repo your-org/notes-app
```

`tm pr queue-check` prints `MERGEABLE`, or `BLOCKED` with the reason. It exits with `1` when a pull request is blocked.

Then merge it:

```bash
tm pr merge 14 --repo your-org/notes-app
```

`tm pr merge` squash-merges the pull request. The body of the pull request becomes the commit message. It deletes the branch and cleans up after the merge. The command refuses, prints a one-line reason and exits non-zero when:

- the body of the pull request fails the same check that `tm pr open` runs;
- the pull request is a draft or carries a `do-not-merge` label;
- a reviewer has requested changes;
- the pull request has merge conflicts;
- a `code-critic` `BLOCK` verdict on the current head commit has no later `APPROVE` or `WARN`;
- a required check is still running or has failed.

A branch that is only behind `main` is not a reason to refuse.

If checks are still running and you want the merge to happen when they pass, queue it instead:

```bash
tm pr merge 14 --repo your-org/notes-app --auto
```

`--auto` arms GitHub auto-merge. Only this mode waits for a running check.

Use `tm pr merge`, not `gh pr merge`. The raw `gh` command skips every refusal above, including the `code-critic` verdict.

What you see

`tm pr merge` prints the merge result, or the one-line reason it refused.

## 6. Check the Clean-Up

`tm pr merge` already removes what the pull request left behind. To see whether anything is left, run the clean-up in dry-run mode:

```bash
tm pr cleanup 14 --repo your-org/notes-app --dry-run
```

`tm pr cleanup` confirms that the pull request is merged, then removes its remote branch, its worktrees, its local branches and any session claim, and finally prunes stale worktree entries. With `--dry-run` it reports what it would remove and changes nothing. Run it without `--dry-run` to remove the leftovers.

To see every worktree tm knows about:

```bash
tm worktrees
```

What you see

`tm pr cleanup --dry-run` lists each clean-up action and whether it has work to do. `tm worktrees` lists the worktrees that tm records.

## Take Issues From a Label

To have tm pick up issues without a prompt, label them for the board and let a watcher dispatch them. The watcher polls once, or keeps polling:

```bash
tm watch poll your-org/notes-app --dry-run
```

`tm watch poll` lists the open issues that carry the routing label, which is `tm-agent` by default. With `--dry-run` it reports what it would dispatch and starts nothing. Change the label with `--label`. Without `--dry-run` and `--execute`, the command only lists. With `--execute`, it dispatches each issue to a managed session, the way `tm ticket` does. `tm watch listen` repeats this on an interval.

Next: [All tutorials](/tutorials)
