---
title: "Factory Mode: Sessions That Pick Up the Next Issue Themselves"
slug: factory-mode
summary: "A factory session sweeps its own board, takes the next ready issue from a ranked list, and drives it to Done without waiting to be prompted."
kind: feature
status: ready
author: bobmatnyc
---

Most AI coding sessions wait for you. You type a request, the session works, and then it stops until you type the next one. A factory session works differently. When a new session starts, the Architect asks you whether it is a factory session and records your answer. A factory session then looks at its own board, open issues and milestones without being prompted. It takes the next issue that is ready, works it, and drives it to Done. It files a new issue only when a finding crosses the fix bar, and it takes any doubt to the Architect, which brings it to you when the decision is yours.

## Why It Matters

If you direct every task yourself, your typing speed sets the pace of the work. The session sits idle between your prompts, and you spend your attention on a question that has a mechanical answer: what should this session do next?

Factory mode answers that question from the project's own records. A factory session takes its next issue with one command, `tm issue next`, which lists open issues that are ready to take, ranked. A factory session uses that command instead of making its own pass over `gh issue list`. Each result names the signal that made it ready and the reason it ranks where it does.

The rest of the loop has written rules too. Done means four things, all of them: the acceptance criteria are met, the required gates pass, a runtime change passed a live check, and the work shipped and closed with evidence. The standard also says when to stop. After the first review, a session gets at most one fix round and one follow-up review. A blocker left after that goes to the Architect (see [the-architect](the-architect)), which decides between closing it and folding it into other work, re-scoping it, or asking you.

## Who It Is For

Factory mode is for anyone whose projects already track work in GitHub issues with written acceptance criteria. The intake command skips any issue without acceptance criteria, so a board of one-line issues gives a factory session nothing to take.

It is also for the person who runs several projects and wants each one to keep moving between check-ins. Each designated session sweeps its own board, so you are not the one carrying work from one project to the next.

It is probably not for a one-off script or a repository where you keep work in your head. A repository with no linked board and no ready label gives the command nothing to list, and it says so.

## What a Factory Session Does

**It sweeps its own board.** Without being prompted, it checks its project board, open issues and milestones, and drives each item to Done.

**It takes issues from a ranked list.** `tm issue next` lists only issues that are ready. An issue is ready when a linked board gives it a ready Status, or when it carries a ready status label. Either one counts. The list skips an issue that is assigned to someone else, and an issue whose body has no acceptance criteria. Results rank by the goal you name first, then by priority label (P0 first), then by age, oldest first.

**It reads the list as up to ten minutes old.** The snapshot is cached for 10 minutes. Before the session claims the one issue it picks, it re-reads that issue and drops it if it closed, gained another assignee, or left a ready Status. If GitHub refuses the read because of a rate limit, the command exits with an error and lists nothing. The session does not fall back to its own search.

**It reviews other people's issues before building.** When an issue was filed by a person, another session or a bot, an agent separate from the builder reviews it first. The questions are whether the problem is still real on the current main branch, whether the requested change is right, whether it is in scope, and whether it is already fixed. When the review is confident, the session works the issue. Any doubt goes up to the Architect. Issues the session filed itself skip this review.

**It keeps its tracking current.** Every issue a factory session files or works carries a milestone, its relationships (parent and sub-issue, blocked-by, linked pull request) and its current state, updated at each transition.

**It posts one board update a day.** Each factory board gets one GitHub Projects status update per day, with a status of `ON_TRACK`, `AT_RISK`, `OFF_TRACK`, `COMPLETE` or `INACTIVE`, and a short body covering what moved, what is blocked and what is next. When several sessions share a board, one session posts it.

**It turns Discussions into tasks.** At each board check it lists the open Discussions in its repositories and adds each new one as a task in its Intent Ledger (see [intent-ledger](intent-ledger)), the file where a session keeps its goals, decisions and tasks outside the conversation. A comment on a Discussion waits for your answer first.

**It keeps your intent explicit.** The goals that rank the list come from a goals file the Architect maintains, and a factory session works toward them. It does not guess your intent.

## How to Start

Factory mode is not a command or a setting. No `tm` flag or config key turns it on. A factory session is a designation: the Architect asks you whether a new session should be one, and it records your answer before it gives the session any work. So the first step is to get an Architect running.

1. Run the installer. It does not start a session. Before you run it, install Claude Code, git, curl, tmux and python3 3.9 or newer. On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   Then open a new terminal, or run `export PATH="$HOME/.cargo/bin:$PATH"`.

   On Linux, the installer does not start the memory and search services. Start them with `trusty-memory start` and `trusty-search start`. On Linux, `trusty-search start` may print Terminated and exit with status 143; the service still starts, and `trusty-search health` confirms it.

2. Set up the Architect with `tm fleet init`. It creates a local-only project and starts the session. After that, `tm architect` starts the Architect or reattaches to it.

   ```bash
   tm fleet init
   ```

3. Add the project to the Architect's watch list, so it sees the project's sessions. The project must already be registered:

   ```bash
   tm fleet project add <project>
   ```

4. Open a coding session on that project. When a new session starts, the Architect asks you whether it should be a factory session, as a multiple-choice question. Say yes and it records that. A session that was started earlier gets asked too, until it has an answer.
5. Put your work where the intake command can see it. Give each issue acceptance criteria, and mark it ready with a board Status of `Ready for Development` or a `status:` label such as `status:ready`. The command uses the labels your repository already has and creates none.
6. Run the intake yourself before you hand it over:

   ```bash
   tm issue next --repo OWNER/REPO --goal G01 --limit 5
   ```

   Add `--json` for a list a script can read, and `--refresh` to skip the cache. `--repo` defaults to the repository in your current directory, and `--limit` defaults to 10. `tm issue next` first shipped in trusty-mpm 1.14.10.

If your repository uses different labels, a per-repository override file, `issue-next.yaml`, maps your ready labels, not-ready labels and priority labels to the command's rules.

Start small. Mark three well-specified issues ready and watch what the session does with them. Widen the board once its choices match what you would have chosen.

## What Is Coming

These are planned or proposed, not shipped:

- **A dashboard view for the Architect in 2.4.0.** The Architect itself is released with trusty-mpm 2.0.0.
- **Shared intent between factories,** so work can move across several of them while staying tied to what you want. This is a design direction and has no implementation yet.

## Where to Go Next

- Read [the-architect](the-architect), the session that designates factory sessions and carries your decisions to them.
- Read the [`tm issue next` reference](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/reference/issue-next.md) for the label mapping and the override file.
- Browse the source and issue tracker at [trusty-tools on GitHub](https://github.com/bobmatnyc/trusty-tools).
