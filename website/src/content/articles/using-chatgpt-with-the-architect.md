---
title: "Using ChatGPT with the Architect"
slug: using-chatgpt-with-the-architect
summary: "Connect a local Codex chat to your running Architect. See what needs your decision, ask a project question, and pick up the reply in the same conversation."
kind: how-to
status: ready
author: Bob
---

Suppose you're reviewing a release in Codex. A test has failed, and you want to know whether another project is already fixing it. The Architect supervises those project sessions. With the Architect Communication plugin, you can ask from the chat where you have the test result. The Architect gets the evidence, and its answer comes back to that conversation.

This guide uses **Codex on the computer running your Architect**. The plugin connects over local MCP (Model Context Protocol). The ChatGPT website and mobile app cannot load this local plugin. The connection to the Architect stays on your machine. Any status or reply you bring into the chat becomes part of that chat’s context.

## Install the plugin

You’ll need Python 3.8 or later, a Codex CLI with the `codex plugin` command, and a running Architect. For a standard Trusty MPM installation, run `tm fleet status --json` on the same machine. Look for the expected project directory and a live binding (`binding.ok` is `true`). If you’re setting up your first Architect, start with the [Trusty Tools installation guide](/install).

[Download Architect Communication 0.1.0 (ZIP)](/downloads/architect-communication-0.1.0.zip). Unzip it somewhere you intend to keep it. In a terminal, change to the extracted `architect-communication-plugin` directory, the one containing `README.md`, and run:

```sh
codex plugin marketplace add .
codex plugin add architect-communication@architect-local
```

Open a **new Codex chat** and ask:

> Find my local Architect and show me which decisions are waiting for me.

A working connection returns a status digest from the Architect’s intent ledger and owner queue. You can start here to find the one decision that would let a project move again.

## Use it during a project

Say you have the failing test open. Ask Codex:

> Ask the Architect whether anyone already owns this test failure. Include the test name and the error from this chat. Check for its reply.

Codex sends a question and gets a message ID. That first receipt means the question reached the inbox. The Architect may be busy. Codex can use the ID to check for a reply later without sending the question twice. When the answer arrives, you can use it alongside the test output to decide whether to investigate or coordinate with the existing owner.

For an update that can wait, say “Send the Architect an FYI that the release notes are ready for review.” An FYI waits for the next digest. Questions, blockers and completion reports wake the Architect. You choose when a project needs attention, and decisions reserved for you stay in your queue.

## How discovery works

For a standard fleet, the plugin asks Trusty MPM which supervisor is registered, checks its running session and binding, and opens that installation’s MCP server over standard input and output. There’s no project path to paste into Codex and no public listener to configure.

An independently launched Architect can advertise a compatible Unix socket in the per-user directory described in the ZIP’s README. If several instances are available, Codex lists them so you can choose. It keeps that instance ID with the message ID when checking for a reply. If discovery returns nothing, ask Codex to show the discovery notes and compare them with the output of `tm fleet status --json`.

For more on how the supervisor prioritizes work and handles owner decisions, read [The Architect](the-architect).
