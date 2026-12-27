---
title: "The Architect Is Released With trusty-mpm 2.0.0"
slug: the-architect
summary: "The Architect ships with trusty-mpm 2.0.0. It is an AI session that represents you across your project sessions, carries your decisions into them, and checks the results."
kind: feature
status: ready
date: 2026-12-23
author: bobmatnyc
---

The Architect is released with [trusty-mpm 2.0.0](https://github.com/bobmatnyc/trusty-tools/releases/tag/trusty-mpm-v2.0.0). Run the installer, then `tm architect`, and it starts.

I asked the Architect that coordinates my projects to review how well memory was working. It sent out a read-only investigation. The review found old session summaries outranking recent decisions, and test messages sitting in live project memory. The Architect checked those findings against the stored records and separated the new problems from work already on the roadmap. Then it brought me a recommendation.

I approved it. The Architect passed my decision to the project manager responsible (the agent that runs delivery for one project), confirmed that the new issues existed, and queued the most urgent one for the next free builder, the coding agent that does the implementation. I had asked one broad question. I never had to carry the answer from one session to another.

## Why It Matters

Run one AI coding session and you are the project manager. Run five and you have a different job. Each session asks questions, reports progress, and waits. Your attention becomes the scarce resource, and you spend it reading reports and copying answers between terminals.

In [trusty-mpm](/tools/trusty-mpm#mpm--multi-agent-project-manager), the project manager hands coding work to specialist agents. That handles the work inside a project. It does not tell you which project deserves your next hour, or whether the answer you gave one session changes what another should do.

The Architect sits above those project managers and represents you. I think of it as a virtual twin. It works from the goals you rank. It reads what the sessions are asking, answers what your earlier decisions already settle, and brings you the rest. The project managers still own delivery inside their projects. You still set the goals.

## Who It Is For

The Architect is for someone running several project sessions at once, each with its own history and unfinished decisions. That is my own situation, and it is why I built it.

It is probably not for you if you use an AI session occasionally on a single project. Another management layer would cost you more than it saves. I also don't have a measured figure yet for the attention it saves or for its own running cost, so I won't give you one.

## What the Architect Does

These are the jobs the Architect does in the current release.

**It works against your ranked goals.** You give it goals in order, each with a finish line. It maps every live session and task to a goal, and the top-ranked goal gets machine capacity first, with the number of coding agents paced against load, memory and disk. A project manager with nothing running gets its next task toward a goal, within that project's own rules and gates. When a project has finished what you asked for, it leaves the project alone and does not invent work.

![Directed goals in ranked order](S3-goals-directed.png)

*Your directed goals in rank order, each with its rank, any staleness flag and a progress bar. The goal titles and project names shown are sample text.*

**It keeps one queue of questions.** A small monitoring program with no AI model watches the sessions and records new questions and dialogs. The Architect reads the session behind each one, checks the project's own memory for earlier rulings, and brings you a multiple-choice question with a recommended answer, the evidence behind it and the goal it serves. Questions are ordered by goal rank, and unrelated work continues while one waits. If you have already answered a project manager in its own session, the Architect reads that answer and does not ask you again.

![The question queue filtered to answered questions](S2-qa-answered.png)

*The single question queue, filtered to questions already answered, with the time of each answer. All eleven titles are sample text.*

![The question queue filtered to pending questions](S2-qa-pending.png)

*The same queue filtered to questions still waiting on you. The question text shown is sample text.*

**It carries your decisions with their conditions.** When you approve an action on conditions, such as a read-only check first and the action only if the named checks pass, the Architect relays those conditions in order, ending with "Stop and report if any gate fails." If it passed along only "approved," it would change what you authorized. Its rules say to relay only what you ruled and never to add an action you did not name.

**It coordinates across repositories.** When a question touches several repositories, each has its own session. Every question and answer between them goes through the Architect, and each project manager stays inside its own repository.

![The projects the Architect watches, grouped by owner](S4b-projects.png)

*The projects the Architect watches, grouped by owner, with each project's stack, live sessions and agents. Project and owner names are sample text, apart from the bobmatnyc owner and its trusty-tools project.*

![Sessions grouped by state](S4-sessions.png)

*Every managed session, filtered by state, with its goal, its current task, a ring showing how full its context is, and whether it is working or waiting. Every row is sample text, including the rows for my own trusty-tools sessions.*

**It separates reported from verified.** A project manager saying tests passed is a report. A command or observation that confirms it is verification. The Architect labels each recorded fact reported until its own command or capture confirms it, and only then verified.

**It records decisions and acts on new information.** Your rulings, goals and outcomes are written to plain files in the Architect's project and to a memory palace, so a replacement session can read them and pick up where an earlier one stopped. When you forward new material, such as messages or a screenshot, it turns them into a table and a brief. The brief tells the project to assess and report, and to make no changes until you rule. If related work is waiting, you can hold it until the research finishes, and the Architect relays the hold.

**It can misread you, so it is built to be checked.** A question from you is not a ruling, and the Architect can mistake one for the other. It can turn a question into an instruction for a project and label it a ruling from you, when you have given none. I treat that as a design requirement: your decisions and the Architect's recommendations have to stay distinct in the record. The Architect's rules forbid labeling its own wording as your ruling, and its handoff digest keeps your rulings, with their source, apart from its inferences.

## How to Start

Start with one project and one goal. The Architect ships in the [trusty-mpm 2.0.0 release](https://github.com/bobmatnyc/trusty-tools/releases/tag/trusty-mpm-v2.0.0).

1. Before you run the installer, install Claude Code, git, curl, tmux and python3 3.9 or newer. On Ubuntu, run `sudo apt-get update && sudo apt-get install -y curl ca-certificates git python3 tmux` (as root, leave out `sudo`), and install Claude Code separately.

   Run the installer. It installs trusty-mpm (`tm`), the services it needs and the Architect's files. It does not start a session.

   ```bash
   curl -sSf https://raw.githubusercontent.com/bobmatnyc/trusty-tools/main/install.sh | sh
   ```

   Then open a new terminal, or run `export PATH="$HOME/.cargo/bin:$PATH"`.

   On Linux, the installer does not start the memory and search services. Start them with `trusty-memory start` and `trusty-search start`. On Linux, `trusty-search start` may print Terminated and exit with status 143; the service still starts, and `trusty-search health` confirms it.

2. Run `tm architect`. The installer prints this as its next step. It starts the Architect and attaches to it, and later runs reattach to it. The Architect's project is a folder called architect under your trusty-mpm-projects directory. It is a local-only project with no remote. Check its state with `tm fleet status`.
3. Tell the Architect your goals in conversation, in rank order. For example: quick builds, effective tests, managed worktrees. It keeps them in a goals file, ranks them, and maps each coding session to one.
4. Add the projects it should watch with `tm fleet project add <project>`, which adds a registered project to the Architect's watch list. The same command group has `remove` and `list`.
5. Let it run for a day, then open the dashboard in your browser at the local address the Architect reports. Its queue of decisions and questions for you is there, and the Architect also keeps a plain-text log of what it did. Look for questions it answered from your earlier decisions and for the ones it brought to you. Correct any answer that is wrong.

Check its recommendations against what you would have decided before you add more projects.

## What Is Coming

The Architect has a dashboard page in 2.0.0, which you open in your browser at the local address the Architect reports. A dashboard view follows in 2.4.0.

## Where to Go Next

- Read the [trusty-mpm 2.0.0 release](https://github.com/bobmatnyc/trusty-tools/releases/tag/trusty-mpm-v2.0.0) for what else changed in it.
- Read [install and run tm](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/getting-started/install-and-run-tm.md) for setup, and the [trusty-mpm page](https://trustytools.dev/tools/trusty-mpm) for how project managers and specialist agents fit together.
- Browse the source and issue tracker at [trusty-tools on GitHub](https://github.com/bobmatnyc/trusty-tools).
