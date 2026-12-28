---
title: "trusty-assistants: An Assistant You Can Ask From the Terminal"
slug: trusty-assistants
summary: "trusty-assistants (binary ta) gives each assistant its own home, memory and instructions. Ask it from a script, or hand a task to trusty-mpm or trusty-code. Coming with its first release."
kind: feature
status: ready
coming: "0.1.0"
author: bobmatnyc
---

Most assistants live inside one chat window. Ask the same question from a script, a cron job or another agent and you start over: no instructions, no history, no memory of what you decided last week.

trusty-assistants (binary `ta`) is the assistant core of the trusty-tools family. Each assistant gets its own home directory, its own instructions and its own memory. You reach it with one command, and you can hand real work to the tools built to do it. It is not released yet. This article covers what it does, how to try it, and where it stops.

## Who It Is For

It is for people who want a standing assistant they can call from anywhere on their machine: a personal helper, a role-based assistant for a team lead, or a front desk that routes coding work to the right tool. It also suits anyone wiring assistants into scripts, because `ta ask` prints the answer on stdout and nothing else.

If you already run trusty-mpm or trusty-code, `ta` is the piece that sits in front of them.

## What It Does

The binary is small. Five commands do most of the work.

- **list** shows the assistant instances you can ask.
- **ask** sends a question to one instance and prints the answer.
- **handoff** passes a task to trusty-mpm or trusty-code.
- **config** manages inference provider keys and your user profile.
- **mcp-serve** exposes `chat` and `dispatch_task` as a stdio MCP server, so another MCP client can talk to your assistants.

An instance is a directory holding an `instructions.md` file. Its conversation history persists, so the next question picks up where the last one stopped. Under the surface, the crate carries channels, listeners, memory, knowledge and an OKG tree, plus access tiers and a usage ledger.

`ta` opens no network listener. A test in the crate fails the build if non-test code binds a TCP or UDP port.

## The One Task It Does Best

Asking a named assistant a question from anywhere, then passing the follow-up work to a tool that can do it.

Create an instance. The id is lowercase letters, digits, `-`, `_` or `.`:

```sh
mkdir -p ~/trusty-agents/helper
printf 'You are a personal assistant.\n' > ~/trusty-agents/helper/instructions.md
```

Ask it something:

```sh
ta ask helper "what did we decide about the release checklist?"
```

The first ask starts a background daemon for that instance, which takes about ten seconds. Later asks reuse it, and it exits when idle. Because the answer lands on stdout alone, a script can capture it.

When the answer is "this needs code", hand it off:

```sh
ta handoff helper --to tc -- "add a --dry-run flag to the export script"
```

`--to tc` sends the task to trusty-code. `--to tm` sends it to a durable trusty-mpm session. Give `--key` and the same task sent twice is replayed once rather than run twice. `ta` prints one JSON line with the key, the target and the target's handle.

## How to Try It

trusty-assistants is at version 0.1.0 and is pre-release. It is not published on crates.io. The crate was renamed from `trusty-agents`, and the old crate was never published either.

There is no public install yet, and the trusty-tools installer does not include trusty-assistants. A signed install script is in the repository for early users.

Once `ta` is installed, check it and list your instances:

```sh
ta --version
ta list
```

The model call needs an inference provider key. `ta config keys --help` shows how to set one.

## Limits

- The agent harness this crate used to be is gone. The orchestrator, the REPL, the workflow engine, the HTTP API, the desktop UI and the Slack and Telegram bot gateways were cut. Coding belongs to trusty-code and multi-project orchestration belongs to trusty-mpm.
- `ta` does not create instances. You write the directory and the instructions file yourself.
- `ta ask` needs an inference provider key and a first-call wait of about ten seconds.
- Data stays where the old tool kept it, under `~/trusty-agents/` and `~/.trusty-agents/`, so the rename moved nothing.

## What Is Coming

The first release of trusty-assistants is coming as 0.1.0. No trusty-mpm release is named for it yet.

Open work on it is tracked in the issue tracker, with no release named. Nothing beyond the crate's current commands is promised here.

## Where to Go Next

- The README, with the full command reference: [README](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-assistants/README.md)

If you keep rewriting the same context into a chat box, give an assistant a home and call it from your terminal.
