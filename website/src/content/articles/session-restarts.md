---
title: "How to Restart a Long Session From Its Intent Ledger"
slug: session-restarts
summary: "Checkpoint, check freshness, clear, resume from the digest, and read the first turn. One restart, step by step, and a plain list of what survives and what does not."
kind: how-to
status: draft
author: Bob
---

Restarting a long session is the moment people dread. You are not sure what the session will remember on the other side. So you wait. The context grows, the agent gets slower and vaguer, and the restart gets made for you.

A restart from a pasted summary restores what was said, and the decisions and open questions go missing first. The [Intent Ledger](intent-ledger.md) keeps them outside the conversation. This how-to is the procedure, from the checkpoint to the first turn after.

It is for you if you run a PM session over work that outlasts one context window, or run the Architect over several of them.

## Before You Start

You need a session that keeps a ledger and sits at a safe boundary: no agent mid-task that a clear would interrupt, and no half-typed draft in the input box. If either is true, wait.

The trigger is the context bar, 250k tokens by default. The poller alerts at 90 percent of it and again at the bar, and clears nothing for you.

## The Steps

1. **Let the session write its ledger.** Ask it to update the session record: what it is doing now, what it does next, who it is waiting on, what it owes, which agents are out and which scheduled jobs are running, each with its id. The digest is built from this record.

2. **Run the freshness check.** The ledger passes when it was written after the last change. Only a fresh ledger allows a clear. If the check says stale, ask the session to update the ledger and check again. If the ledger cannot be read, stop and read the troubleshooting section below.

3. **Clear, alone.** Send `/clear` as its own message, with the input box empty. Confirm the conversation reset before you go on.

4. **Resume from the digest.** After the clear, the session is told to read its ledger digest and continue from the next step. It skips `/tm-session-resume` and the catch-up tool, which belong to the older path.

5. **Read the first turn.** Send no new work yet. Check that it names the right next step, says who it waits on and claims no parked task. A good first turn also compares the commit log since the ledger's last boundary with what the ledger expected, so edits made while the session was away get noticed.

6. **Check the scheduled jobs.** After a `/clear` in the same process, list them. Each job that existed before should still be there, once. The resumed session must not create them again.

A relaunch in a new process is the other case, such as a restart onto a fresh process or account. Session crons die with the old process, so the resume re-creates each cron listed in the digest exactly once. The rule is short: after a clear, keep your scheduled jobs. After a full relaunch, recreate each one once.

For the Architect itself, one command does the restart: `tm architect restart`. Before it restarts, it checks that its ledger was written recently and that the session is idle. If not, it refuses and says why.

## One Real Restart

**Checkpoint and clear** (times are elapsed):

1. The Architect asked the session to write its ledger. The session answered "ledger fresh".
2. The Architect ran the freshness check on that ledger. Exit 0, a version number, no agents, no jobs, input box empty.
3. At T+0s the Architect sent `/clear` and confirmed the reset banner.
4. At T+14s it sent the resume prompt: run the ledger digest, skip the catch-up tool.
5. The session reported resumed and went on with its open task, 14 seconds after the clear.

**Resume and first turn.** In a second restart, a session was relaunched in a fresh process. It ran the digest only, with no catch-up and no session-resume command. The digest reported the ledger fresh and listed the open tasks, the waits and the owed items. No jobs were scheduled.

On its first turn the session compared the repository's commit log since the ledger's last boundary with what the ledger expected. The owner had made several edits in the meantime. The session updated the affected task notes, recorded a new boundary and carried on. I would copy that comparison.

## What Survives

**Survives the restart:**

- Goals, decisions, asks and tasks. They live in the ledger file, not in the conversation. A decision you answered stays answered.
- The session record: the next step, who the session waits on, what it owes.
- Scheduled jobs and monitors, through a `/clear` in the same process. They keep firing, which is why the resume creates none.

**Does not survive:**

- The conversation. `/clear` resets it, and nothing in the ledger replays it.
- Anything the session never wrote down. That is why step 1 comes first.
- Detail beyond the digest. The digest is a short summary, not a transcript.
- A running agent's own conversation, which was never in the ledger. Do not assume an agent keeps running through a clear. Let agents finish, or record each agent's id before you clear.
- Scheduled jobs, through a relaunch in a new process. They die with the old one, and the resume re-creates each from the digest.
- Jobs created a second time after a `/clear`. They do not replace the first set. They double it.

## Troubleshooting

**The check says stale.** The session changed something after its last write. Ask it to update the ledger and check again. Never clear on a stale digest.

**The check says the ledger is missing or unreadable.** Do not run `init` because a read printed a missing-state message. `init` creates a new, empty ledger. Only the Architect runs it, to give a session without a ledger one. Stop and report the path tried.

**The ledger is elsewhere.** A session in a worktree sits apart from its ledger. Pass the location explicitly.

**Jobs are firing twice.** The resume re-created them after a `/clear`, when they had survived. List them with their ids and remove the duplicates.

**The restore looks wrong.** Keep the state and ask. Do not loop.

**No ledger.** The session keeps the older steps: `/tm-session-pause`, then `/clear`, then `/tm-session-resume`, each verified before the next.

## What Is Coming

A Rust port of the ledger tools is in progress and partly released. It is targeted to complete with 2.0.0.

## Where to Go Next

- Read [the Intent Ledger](intent-ledger.md) for what a ledger holds.
- Read [the Architect](the-architect.md) for supervising refreshes across a fleet.
- On your next long session, run the freshness check before you reach the bar.
