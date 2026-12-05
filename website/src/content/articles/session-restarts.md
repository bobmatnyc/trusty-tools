---
title: "How to Restart a Long Session From Its Intent Ledger"
slug: session-restarts
summary: "How a session reload works: what the ledger saves first, what a clear wipes, what the session reads to resume, and what you check after."
kind: how-to
status: draft
author: Bob
---

A long session gets slower and vaguer as its context fills. The fix is a reload: save what the session knows, clear the conversation, and resume from the saved record. The Architect can run a reload for a session it watches, and you can run one yourself.

People put reloads off because they are not sure what the session will remember on the other side. So they wait. The context grows, and the restart gets made for them.

A restart from a pasted summary restores what was said, and the decisions and open questions go missing first. The [Intent Ledger](intent-ledger.md) keeps them outside the conversation, which is what lets a session come back from a clear and keep working. Below is what a reload saves, what it clears, what the session reads to resume, and what you check afterward.

It is for you if you run a PM session over work that outlasts one context window, or run the Architect over several of them.

## Why Reload a Session

The trigger is the context bar, 250k tokens by default. The poller alerts at 90 percent of it and again at the bar. It clears nothing for you, so the reload stays a decision, made by you or by the Architect for a session it watches.

A reload with a current ledger is fast. In the real one described below, the session was back on its open task 14 seconds after the clear.

## What Is Saved First

Before anything is cleared, the session writes its ledger. Goals, decisions, asks and tasks already live there. The reload brings the session record up to date: what the session is doing now, what it does next, who it is waiting on, what it owes, which agents are out and which scheduled jobs are running, each with its id. The digest the session reads on the other side is built from this record.

A freshness check then decides whether the clear can go ahead. The ledger passes when it was written after the last change, and only a fresh ledger allows a clear. A stale result means the session changed something after its last write. It updates the ledger and the check runs again.

The session also has to sit at a safe boundary: no agent mid-task that a clear would interrupt, and no half-typed draft in the input box. If either is true, wait.

## What Is Cleared

The clear is `/clear`, sent as its own message with the input box empty. It resets the conversation. Nothing in the ledger replays the conversation, so anything the session never wrote down is gone. That is why the save comes first.

A clear keeps the process running, which matters for scheduled jobs. Scheduled jobs and monitors keep firing through a `/clear`. A relaunch in a new process is the other case, such as a restart onto a fresh process or account. Session crons die with the old process.

## How the Session Resumes

After the clear, the session is told to read its ledger digest and continue from the next step. The digest is a short summary of the ledger, and reading it comes first. The session skips `/tm-session-resume` and the catch-up tool, which belong to the older path.

What the resume does with scheduled jobs depends on what ended. After a `/clear` in the same process, the jobs are still running, so the resume creates none. After a relaunch, the resume re-creates each cron listed in the digest exactly once. The rule is short: after a clear, keep your scheduled jobs. After a full relaunch, recreate each one once.

A good first turn also compares the commit log since the ledger's last boundary with what the ledger expected, so edits made while the session was away get noticed.

## What Survives, and What You Redo

**Survives the reload:**

- Goals, decisions, asks and tasks. They live in the ledger file, not in the conversation. A decision you answered stays answered.
- The session record: the next step, who the session waits on, what it owes.
- Scheduled jobs and monitors, through a `/clear` in the same process. They keep firing, which is why the resume creates none.

**Does not survive:**

- The conversation. `/clear` resets it, and nothing in the ledger replays it.
- Anything the session never wrote down.
- Detail beyond the digest. The digest is a short summary, not a transcript.
- A running agent's own conversation, which was never in the ledger.
- Scheduled jobs, through a relaunch in a new process. They die with the old one, and the resume re-creates each from the digest.

**What you check and redo:**

- Read the first turn before you send new work. Check that it names the right next step, says who it waits on and claims no parked task.
- Check the scheduled jobs. After a `/clear`, list them: each job that existed before should still be there, once. Jobs created a second time do not replace the first set. They double it.
- Handle agents before the clear. Do not assume an agent keeps running through a clear. Let agents finish, or record each agent's id first.

## One Real Reload

The Architect asked a session to write its ledger, and the session answered "ledger fresh". The freshness check on that ledger returned exit 0, a version number, no agents, no jobs and an empty input box. At T+0s the Architect sent `/clear` and confirmed the reset banner. At T+14s it sent the resume prompt: run the ledger digest, skip the catch-up tool. The session reported resumed and went on with its open task.

In a second restart, a session was relaunched in a fresh process. It ran the digest only, with no catch-up and no session-resume command. The digest reported the ledger fresh and listed the open tasks, the waits and the owed items. No jobs were scheduled.

On its first turn that session compared the repository's commit log since the ledger's last boundary with what the ledger expected. I had made several edits in the meantime. The session updated the affected task notes, recorded a new boundary and carried on. I would copy that comparison.

## Reload Today

For a PM session, these are the moves you make:

1. Ask the session to update its ledger and session record.
2. Run the freshness check, and repeat step 1 until it says fresh.
3. Send `/clear` as its own message, with the input box empty, and confirm the conversation reset.
4. Read the first turn and check the scheduled jobs, as above.

For the Architect itself, one command does the restart: `tm architect restart`. Before it restarts, it checks that its ledger was written recently and that the session is idle. If not, it refuses and says why.

## Troubleshooting

**The check says stale.** The session changed something after its last write. Ask it to update the ledger and check again. Do not clear on a stale digest.

**The check says the ledger is missing or unreadable.** Do not run `init` because a read printed a missing-state message. `init` creates a new, empty ledger. Only the Architect runs it, to give a session without a ledger one. Stop and report the path tried.

**The ledger is elsewhere.** A session in a worktree sits apart from its ledger. Pass the location explicitly.

**Jobs are firing twice.** The resume re-created them after a `/clear`, when they had survived. List them with their ids and remove the duplicates.

**The restore looks wrong.** Keep the state and ask. Do not loop.

**No ledger.** The session keeps the older steps: `/tm-session-pause`, then `/clear`, then `/tm-session-resume`, each verified before the next.

## What Is Coming

A single reload command is coming, which you type or the Architect sends to a session. It runs the save, clear and resume steps above for you.

A Rust port of the ledger tools is in progress and partly released. It is targeted to complete with 2.0.0.

## Where to Go Next

- Read [the Intent Ledger](intent-ledger.md) for what a ledger holds.
- Read [the Architect](the-architect.md) for supervising reloads across a fleet.
- On your next long session, run the freshness check before you reach the bar.
