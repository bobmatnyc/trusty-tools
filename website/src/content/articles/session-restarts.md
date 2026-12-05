---
title: "How to Restart a Long Session From Its Intent Ledger"
slug: session-restarts
summary: "How a session reload works: what is saved first, what a clear wipes, what the session reads to resume, and the one command coming to do it all."
kind: how-to
status: draft
author: Bob
---

A long session gets slower and vaguer as its context fills. The fix is a reload: save what the session knows, clear the conversation, and resume from the saved record. You can run a reload yourself, and the Architect can send one to a session it watches.

People put reloads off because they are not sure what the session will remember on the other side. So they wait. The context grows, and the restart gets made for them.

A restart from a pasted summary restores what was said, and the decisions and open questions go missing first. The [Intent Ledger](intent-ledger.md) keeps them outside the conversation, which is what lets a session come back from a clear and keep working. Below is what a reload saves, what it clears, what the session reads to resume, and what you check afterward. Today that takes about six steps. One command that does all of it is coming.

It is for you if you run a PM session over work that outlasts one context window, or run the Architect over several of them.

## Why Reload a Session

The trigger is the context bar. The poller alerts as a session nears the bar and again when it reaches it. It clears nothing for you, so the reload stays a decision, made by you or by the Architect for a session it watches.

## What Is Saved First

Before clearing, the session writes down its goals, decisions, asks, tasks, recent actions and reminders, and where it stopped. Where it stopped is the session record: what the session is doing now, what it does next, who it is waiting on, what it owes, which agents are out and which scheduled jobs are running, each with its id. The digest the session reads on the other side is built from this record.

A freshness check then decides whether the clear can go ahead. The ledger passes when it was written after the last change, and only a fresh ledger allows a clear. If the saved record is out of date or cannot be read, the reload stops and nothing is cleared. A stale result means the session changed something after its last write. It updates the ledger and the check runs again.

The session also has to sit at a safe boundary: no background agent running and no half-typed draft in the input box. A busy session is not reloaded. It waits.

## What Is Cleared

The clear is `/clear`, sent as its own message with the input box empty. A reload clears the conversation, not the project. Files, branches, memory and the ledger are untouched.

Nothing in the ledger replays the conversation, so anything the session never wrote down is gone. That is why the save comes first.

## How the Session Resumes

After the clear, a resume prompt points the session at its saved record. The session reads its own saved record first, then continues the task it was on. That record is the digest, a short summary of the ledger, not a transcript.

A good first turn also compares the commit log since the ledger's last boundary with what the ledger expected, so edits made while the session was away get noticed.

## What Survives, and What You Redo

**Survives the reload:**

- Goals, decisions, asks and tasks. They live in the ledger file, not in the conversation. A decision you answered stays answered.
- The session record: the next step, who the session waits on, what it owes.
- Reminders. They are attached to tasks and come back with the saved record.
- Files, branches and saved memory.

**Does not survive:**

- The conversation.
- Anything the session never wrote down.
- Detail beyond the digest.

**Not yet confirmed:**

- Scheduled jobs. The reload procedure treats them as still running after a clear and does not create them again, because a second copy would run twice. The Claude Code documentation does not say what a clear does to them, so check the list yourself.
- Background agents. No source says whether a running agent survives a clear, which is why a reload waits until none is running.

**What you check and redo:**

- Read the first turn before you send new work. Check that it names the right next step, says who it waits on and claims no parked task.
- List the scheduled jobs. Each job that existed before should be there once. Jobs created a second time do not replace the first set. They double it.
- Let background agents finish before you reload, and record each agent's id.

A full restart in a new process is a different case. After a full restart, scheduled jobs may need to be created once again. After a reload they do not.

## One Real Reload

The Architect asked a session to write its ledger, and the session answered "ledger fresh". The freshness check on that ledger returned exit 0, a version number, no agents, no jobs and an empty input box. At T+0s the Architect sent `/clear` and confirmed the reset banner. At T+14s it sent the resume prompt, pointing the session at its digest. The session reported resumed and went on with its open task.

In a second restart, a session was relaunched in a fresh process. It ran the digest only, with no catch-up and no session-resume command. The digest reported the ledger fresh and listed the open tasks, the waits and the owed items. No jobs were scheduled.

On its first turn that session compared the repository's commit log since the ledger's last boundary with what the ledger expected. I had made several edits in the meantime. The session updated the affected task notes, recorded a new boundary and carried on. I would copy that comparison.

## Reload Today, and the Command That Replaces It

Today a reload of a PM session is about six separate steps, each checked before the next:

1. Confirm the safe boundary: no background agent running and an empty input box.
2. Ask the session to update its ledger and session record.
3. Run the freshness check, and repeat step 2 until it says fresh.
4. Send `/clear` as its own message and confirm the conversation reset.
5. Let the resume prompt point the session at its saved record.
6. Read the first turn and list the scheduled jobs, as above.

A reload will be one command: `tm sessions reload`, typed in the session or sent by the Architect. It is coming, with no release date yet. It also accepts `tm session reload`, and it takes an optional session; with none, it reloads the session it runs in. The planned behaviour covers the six steps:

- It saves the session's state to the ledger and verifies the save.
- If the saved record is out of date or cannot be read, it stops with a clear message and clears nothing.
- It clears the conversation.
- It resumes from the ledger's summary.
- If background agents are running, it lists them first and refuses unless you force it. A forced run lists what it drops.

The Architect will ask a session to reload with one message instead of six.

For the Architect itself, one command does the restart today: `tm architect restart`. Before it restarts, it checks that its ledger was written recently and that the session is idle. If not, it refuses and says why.

## Troubleshooting

**The check says stale.** The session changed something after its last write. Ask it to update the ledger and check again. Do not clear on a stale digest.

**The check says the ledger is missing or unreadable.** Do not run `init` because a read printed a missing-state message. `init` creates a new, empty ledger. Only the Architect runs it, to give a session without a ledger one. Stop and report the path tried.

**The ledger is elsewhere.** A session in a worktree sits apart from its ledger. Pass the location explicitly.

**Jobs are firing twice.** They were created again after the reload. List them with their ids and remove the duplicates.

**The restore looks wrong.** Keep the state and ask. Do not loop.

**No ledger.** Sessions without a ledger save a pause snapshot instead: tasks, git state and next steps. The session keeps the older steps: `/tm-session-pause`, then `/clear`, then `/tm-session-resume`, each verified before the next.

## What Is Coming

- `tm sessions reload`, the one-command reload described above. No release date yet.
- A Rust port of the ledger tools, in progress and partly released.

## Where to Go Next

- Read [the Intent Ledger](intent-ledger.md) for what a ledger holds.
- Read [the Architect](the-architect.md) for supervising reloads across a fleet.
- On your next long session, run the freshness check before you reach the bar.
