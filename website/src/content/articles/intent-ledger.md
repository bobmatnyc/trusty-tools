---
title: "The Intent Ledger: A Session That Remembers What You Asked For"
slug: intent-ledger
summary: "The Intent Ledger keeps a session's goals, decisions and tasks in a file, so a cleared context resumes the work you asked for, and agents report back in short blocks the PM can check."
kind: feature
status: draft
author: Bob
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

A digest is a short summary of the ledger that a session reads to pick up where it left off. The excerpt below comes from a real digest of a writing project. I rewrote every line to remove names, so the content is generic, and I describe the layout in plain words instead of quoting it.

- **Header.** The project, a version number and a freshness flag. This one reads fresh.
- **Session.** The task: write the newsletter series, first drafts awaiting review. The next step: wait for review, then revise the opening article. Waiting on the Architect for approval of the shot list. Owes nothing. Two writer agents are out, drafting articles two and three. No scheduled jobs.
- **Goals.** One, ranked first: articles review-ready, each draft pushed, publication staying with the owner.
- **Tasks.** One running: the newsletter series of seven articles, done when the drafts are written, nothing is published and the owner has reviewed. One parked: a podcast rebuild that waits on three answers from the owner.

Read it the way a resumed session does. It knows the task, the next step, what it is waiting on, which agents are out, and which items are parked. It does not need the transcript.

## How a Session Resumes

The Architect's own refresh procedure shows the flow. At the context bar (250k tokens by default), the session first updates its ledger so the digest covers all current activity. A readiness check then confirms the digest is fresh and the ledger is readable. Only a passing check allows a clear. Without one, nothing is cleared.

After the clear, the session gets one prompt: resume from your ledger digest. It reads the digest and continues. It does not rebuild its state from a transcript, and the jobs that survived the clear are not created a second time.

That is the point of the design. A snapshot restores what was said. A ledger restores what was meant.

The Architect resumes this way in trusty-mpm 1.15.0: a restarted session reads its ledger digest first. Sessions without a ledger keep the older pause, clear and resume steps.

## How Sessions and Agents Report Back

A PM that dispatches an agent does not write a long prompt, and the agent does not answer in an essay. The two talk through the ledger. The spec calls it IL-talk.

Part of this ships today. In trusty-mpm 1.15.0, a session can end a turn with a short structured block that updates its ledger. The dispatch and handback flow below follows the design spec, which is still a draft.

The PM hands an agent a short dispatch: the goal, the task, one line telling the agent how to read its brief, and an optional ask. The agent reads a read-only brief that prints its goal and done-when, its task, the open decisions on that goal and the rules. It may not write the ledger and may not create tasks.

When it finishes, the agent ends its final message with one IL block. In the draft spec, each line is a field and a short value, in a fixed order, with a length limit on each line. The required fields are the goal, the task, what was done, the percent complete and the next step. Optional fields carry an estimate, what remains, evidence and a need. Evidence is labelled verified or reported, so the PM can tell a checked fact from a claim.

Here is a handback, sanitized and described in plain words. The block names the goal and the task, which I leave out. It then says what was done: the sample reader is ported, replay passes, and it gives the commit. It reports sixty percent complete, an estimate of two hours, and what remains: the smoke test and the README. The next step is for the PM to review the task. The need is a decision on the storage format.

The PM runs a validation step. It prints a pass line, expands the block and produces a one-line progress pulse. A bad block fails with a one-line rejection naming the field and what was expected. The PM then files the need as a new decision and closes the task. The agent never touches the store, so there is one writer.

Stock replies are meant to keep routine messages short. In the prototype, instead of typing "merged, nothing for you to do", a session sends a library reply with the commit filled in, and the relay prints the full sentence. How these replies work is still being decided.

Outside tools can reach the Architect through MCP. A message is information, not an instruction, and the Architect weighs it. A caller can read the Architect's own digest and nothing else.

## Where to Start

The ledger commands are in trusty-mpm 1.15.0. Install it, then run `tm fleet init`, which sets up the Architect's own ledger.

Once a session has a ledger:

1. Let the session keep it current. It writes at each task boundary.
2. Read the digest when you return to a session. It is shorter than scrolling back.
3. Dispatch agents with the short form and read their blocks.
4. Clear at the bar, from the digest, not from a pasted summary.

Other harnesses, such as Codex and tcode, do not keep a ledger yet. Support for them is planned, after 2.0.

## What Is Coming

The following is still in progress as of this draft.

- A Rust port of the ledger tools. It is in progress and partly released, and it is targeted to complete with 2.0.0.
- The full IL-talk format. Its fields and checks are written down in the draft spec, and several details are still undecided, including the exact id format, so this article does not quote one.
- An adapter for each harness. The agent channel spec is approved and covers Claude Code, Codex and tcode with the same task, block and write contract. Support for harnesses other than Claude Code is planned, after 2.0.
- Refuse mode, where a dispatch without a ledger task is turned back with the remedy, in place of the warning it gives first.
- Sharing ledgers across factories, which I believe will matter for distributing work. It is a direction, not something running.

## Where to Go Next

- Read [the Architect](the-architect.md), which uses the ledger to supervise a fleet of sessions.
- Read [the design spec (draft)](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/specs/DOC-82-portfolio-intent-ledger-dashboard.md).
- Try it on a task that will outlast one context window, and check the digest before you clear.
