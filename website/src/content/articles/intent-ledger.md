---
title: "The Intent Ledger: A Session That Remembers What You Asked For"
slug: intent-ledger
summary: "The Intent Ledger keeps a session's goals, decisions and tasks in a file, so a cleared context resumes the work you asked for, and agents report back in short blocks the PM can check."
kind: feature
status: draft
author: Bob Matsuoka
---

A long agent session ends the same way every time. The context fills, the tool compacts it or you clear it, and the next turn starts from a summary. The summary says what happened. It often does not say what you decided, what you ruled out, or what the session still owes you.

I have watched that loss cost real work. An instruction from early in the session is not repeated in recent turns, so it drops out of the summary. The agent carries on, confident and wrong. You discover it an hour later.

The Intent Ledger is trusty-mpm's answer. It keeps what you want, what has been decided and what is in flight in a small structured record outside the conversation. When the context goes, the record stays, and the session resumes from it.

## Who It Is For

The Intent Ledger is for anyone who runs a PM session over work that outlasts one context window: a migration, a feature across several repositories, a week of review. If you have ever pasted "here is where we were" into a fresh session, this replaces the paste.

It is also for anyone who runs several sessions at once. A ledger gives each session a report you can read in a few lines, and gives the [Architect](the-architect.md) the same view across all of them.

It is less useful for a ten-minute task. A short session never reaches the point where it loses anything.

## What a Ledger Holds

A ledger is a structured file, one per session, kept in the project. It has four kinds of record and one summary.

- **Goals** are what the work is for. Each is ranked and carries a done-when line, so "finished" has a definition.
- **Decisions** are questions that need an answer, with options and a recommendation. Once answered, the answer is kept, so a settled question stays settled.
- **Asks** are things the session needs from you or from another session.
- **Tasks** are the units of work, each tied to a goal and marked open, running, parked or done.
- **The session record** is one short entry, rewritten whole, that says what the session is doing now, what it does next, who it is waiting on and what it owes. It also lists running agents and scheduled jobs. It is capped at 8 KB so it stays readable.

The session writes the ledger as it works: when a decision is raised, and again at every task boundary. A check reports whether the record is fresh or stale, meaning whether anything changed after the last write.

### What Reading One Looks Like

A digest is the ledger printed for a reader, held to a budget of 3,000 tokens. The excerpt below comes from a real digest of a writing project. I rewrote every line to remove names, so the content is generic, and I describe the layout in plain words instead of quoting it. [CONFIRM: does the digest layout ship in 1.15.0, so it can be quoted]

- **Header.** The project, a version number and a freshness flag. This one reads fresh.
- **Session.** The task: write the newsletter series, first drafts awaiting review. The next step: wait for review, then revise the opening article. Waiting on the Architect for approval of the shot list. Owes nothing. Two writer agents are out, drafting articles two and three. No scheduled jobs.
- **Goals.** One, ranked first: articles review-ready, each draft pushed, publication staying with the owner.
- **Tasks.** One running: the newsletter series of seven articles, done when the drafts are written, nothing is published and the owner has reviewed. One parked: a podcast rebuild that waits on three answers from the owner.

Read it the way a resumed session does. It knows the task, the next step, what it is waiting on, which agents are out, and which items are parked. It does not need the transcript.

## How a Session Resumes

The Architect's own refresh procedure shows the flow. At the context bar (250k tokens by default), the session first updates its ledger so the digest covers all current activity. A readiness check then confirms the digest is fresh and the ledger is readable. Only a passing check allows a clear. Without one, nothing is cleared.

After the clear, the session gets one prompt: resume from your ledger digest. It reads the digest and continues. It does not rebuild its state from a transcript, and the jobs that survived the clear are not created a second time.

That is the point of the design. A snapshot restores what was said. A ledger restores what was meant.

Sessions that keep a ledger use this path. Sessions without one keep the older pause, clear and resume steps. [CONFIRM: which release ships the ledger-based resume to users, and the command a user types to resume]

## How Sessions and Agents Report Back

A PM that dispatches an agent does not write a long prompt, and the agent does not answer in an essay. The two talk through the ledger. The spec calls it IL-talk.

The PM hands an agent a short dispatch: the goal, the task, one line telling the agent how to read its brief, and an optional ask. The agent reads a read-only brief that prints its goal and done-when, its task, the open decisions on that goal and the rules. It may not write the ledger and may not create tasks.

When it finishes, the agent ends its final message with one IL block. Each line is a field and a short value, in a fixed order, kept short. [CONFIRM: does the field order and the 240-character line limit ship in 1.15.0] The required fields are the goal, the task, what was done, the percent complete and the next step. Optional fields carry an estimate, what remains, evidence and a need. Evidence is labelled verified or reported, so the PM can tell a checked fact from a claim.

Here is a handback, sanitized and described in plain words. [CONFIRM: does the block syntax ship in 1.15.0, so it can be quoted] The block names the goal and the task, which I leave out. It then says what was done: the sample reader is ported, replay passes, and it gives the commit. It reports sixty percent complete, an estimate of two hours, and what remains: the smoke test and the README. The next step is for the PM to review the task. The need is a decision on the storage format.

The PM runs a validation step. It prints a pass line, expands the block and produces a one-line progress pulse. A bad block fails with a one-line rejection naming the field and what was expected. The PM then files the need as a new decision and closes the task. The agent never touches the store, so there is one writer.

Stock replies, which I describe here and do not quote, keep routine messages short. Instead of typing "merged, nothing for you to do", a session sends a library reply with the commit filled in, and the relay prints the full sentence. The prototype library holds a handful: an MCP reply is waiting, a pin request answer, a builder-band notice, an acknowledgement, and the clear-and-resume notice.

Outside tools can reach the Architect through MCP. A message is information, never an owner ruling, and the Architect weighs it. A caller can read the Architect's own digest and nothing else.

## Where to Start

[CONFIRM: install and enablement steps for the ledger in the shipping release, including how a project gets a ledger and the exact commands]

The spec says tm provisions the ledger itself: initializing a project creates its store, hooks and the PM instruction section, with nothing copied by hand. [CONFIRM: that tm init does this in 1.15.0]

Once a session has a ledger:

1. Let the session keep it current. It writes at each task boundary.
2. Read the digest when you return to a session. It is shorter than scrolling back.
3. Dispatch agents with the short form and read their blocks.
4. Clear at the bar, from the digest, not from a pasted summary.

[CONFIRM: whether Codex sessions and tcode sessions speak IL today]

## What Is Coming

The following is specified, not released, as of this draft.

- The Rust implementation of the ledger and its daemon methods, so every session shares one writer. It is coming in 2.0.0. The spec status is draft. [CONFIRM: that the Rust implementation ships in 2.0.0]
- IL-talk as a standard in the Rust port. The spec records it as prototype code today, with no implementation in the repository yet. Several details are open owner decisions, including the exact id format, so this article does not quote one.
- An adapter for each harness. The agent channel spec is approved and covers Claude Code, Codex and tcode with the same task, block and write contract. Claude Code is the working case. The tcode and Codex adapters sit on a test branch, and the spec says no release contains them before 2.0. Codex launch from tm is not built.
- Refuse mode, where a dispatch without a ledger task is turned back with the remedy, in place of the warning it gives first.
- Sharing ledgers across factories, which I believe will matter for distributing work. It is a direction, not something running.

## Where to Go Next

- Read [the Architect](the-architect.md), which uses the ledger to supervise a fleet of sessions.
- Read the ledger documentation at [CONFIRM: docs URL].
- Try it on a task that will outlast one context window, and check the digest before you clear.
