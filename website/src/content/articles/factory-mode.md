---
title: "Factory Mode: Sessions That Pick Up the Next Issue Themselves"
slug: factory-mode
summary: "A factory session sweeps its own board, takes the next ready issue from a ranked list, and drives it to Done without waiting to be prompted."
kind: feature
status: draft
author: Bob Matsuoka
---

Most AI coding sessions wait for you. You type a request, the session works, and then it stops until you type the next one. A factory session works differently. When a new session starts, the Architect asks you whether it is a factory session and records your answer. A factory session then looks at its own board, open issues and milestones without being prompted. It takes the next issue that is ready, works it, and drives it to Done. It files a new issue only when a finding crosses the fix bar, and it takes any doubt to the Architect, which brings it to you when the decision is yours.

## Why It Matters

If you direct every task yourself, your typing speed sets the pace of the work. The session sits idle between your prompts, and you spend your attention on a question that has a mechanical answer: what should this session do next?

Factory mode answers that question from the project's own records. A factory session takes its next issue with one command, `tm issue next`, which lists open issues that are ready to take, ranked. A factory session uses that command instead of making its own pass over `gh issue list`. Each result names the signal that made it ready and the reason it ranks where it does.

The rest of the loop has written rules too. Done means four things, all of them: the acceptance criteria are met, the required gates pass, a runtime change passed a live check, and the work shipped and closed with evidence. The standard also says when to stop. After the first review, a session gets at most one fix round and one follow-up review. A blocker left after that goes to the Architect (see [the-architect](the-architect)), which decides between closing it and folding it into other work, re-scoping it, or asking you.

[CONFIRM: one concrete outcome from Bob's own factory sessions, with a source he can check. None of the material reviewed qualifies. The AI adoption ladder draft covers other people's factories, and the vacation-week measurements describe the Intent Ledger, not factory sessions.]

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

1. Run the installer. It does not start a session. You need Claude Code, git and tmux.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

2. Start the Architect. `tm architect` starts the session, or reattaches if it is already running. If you set up by hand, `tm fleet init` creates a local-only project and starts the session. Installing and setting up the Architect by default is still open for 2.0.0 (see What Is Coming).

   ```bash
   tm architect
   ```

3. Add the project to the Architect's watched set, so it sees the project's sessions:

   ```bash
   tm fleet project add <path>
   ```

   [CONFIRM: exact argument form of `tm fleet project add`]
4. Open a coding session on that project. When a new session starts, the Architect asks whether it is a factory session, as a multiple-choice question. Answer yes. A designated session gets the factory rules in the first instruction the Architect relays to it. [CONFIRM: how to designate a factory session, in the exact steps a reader follows, and whether a session that is already running can be designated later]
5. Put your work where the intake command can see it. Give each issue acceptance criteria, and mark it ready with a board Status of `Ready for Development` or a `status:` label such as `status:ready`. The command uses the labels your repository already has and creates none.
6. Run the intake yourself before you hand it over:

   ```bash
   tm issue next --repo OWNER/REPO --goal G01 --limit 5
   ```

   Add `--json` for a list a script can read, and `--refresh` to skip the cache. `--repo` defaults to the repository in your current directory, and `--limit` defaults to 10. `tm issue next` is in trusty-mpm 1.15.0, the current release on crates.io.

If your repository uses different labels, a per-repository override file, `issue-next.yaml`, maps your ready labels, not-ready labels and priority labels to the command's rules.

Start small. Mark three well-specified issues ready and watch what the session does with them. Widen the board once its choices match what you would have chosen.

## What Is Coming

These are planned or proposed, not shipped:

- **The Architect release, coming in 2.0.0.** Still open for it: installing and setting up the Architect by default, and moving its helper scripts to Rust. [CONFIRM: whether any factory-session work is in 2.0.0, since no open 2.0.0 item is named for it]
- **A dashboard view in 2.1.0,** after 2.0.0.
- **A multi-session managed runner.** The metacoding vision spec, which is still a draft, describes a runner that provisions and tears down many sessions from templates, so a factory scales past the sessions you start by hand. [CONFIRM: whether to name the runner in public text, and its release]
- **Shared intent between factories,** so work can move across several of them while staying tied to what you want. This is a design direction and has no implementation yet.

## Where to Go Next

- Read [the-architect](the-architect), the session that designates factory sessions and carries your decisions to them.
- Read the `tm issue next` reference in the trusty-tools docs for the label mapping and the override file. [CONFIRM: public docs URL]
- Browse the source and issue tracker at [trusty-tools on GitHub](https://github.com/bobmatnyc/trusty-tools).
