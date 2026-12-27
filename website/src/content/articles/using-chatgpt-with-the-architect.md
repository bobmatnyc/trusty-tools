---
title: "Using ChatGPT with the Architect"
slug: using-chatgpt-with-the-architect
summary: "Use a local Codex chat in the ChatGPT desktop app to get a personal briefing from the Architect or talk through a project decision by voice."
kind: how-to
status: ready
author: bobmatnyc
---

I want to be able to ask two questions in one breath: “How much time do I have before my next meeting, and what does the Architect need from me?” My calendar knows the first answer. The Architect knows the second. I open a local Codex chat in the ChatGPT desktop app on the computer running my Architect. The plugin gives that chat a line to my projects, so I can ask the personal assistant I already use for both answers.

## Get a briefing that fits your day

Give ChatGPT a time budget and a reason for asking. If your calendar is connected in the same chat, try:

> Check my calendar and ask the Architect what’s waiting on me. Which decision can I settle before my next call? Leave me five minutes to prepare.

The calendar supplies the window. The Architect supplies the open questions and which projects they affect. ChatGPT can put those together and explain why one decision deserves the time. You can also give it the constraint yourself: “I have ten minutes before I leave. Which question would unblock someone today?” The plugin supplies the project context. Calendar access comes from the connection you choose in ChatGPT.

## Talk to the Architect on a walk or a drive

Sometimes I want a conversation I can have with my hands full. On a walk, I might ask, “What’s the one thing waiting on me?” After hearing the answer, I can interrupt: “Hang on. What happens if we wait until tomorrow?” Then: “Ask the Architect who that would hold up. Read me the reply when you get it.” That last turn matters. I can change my question as I learn something, and the Architect can answer back.

Start on the computer running the Architect. After installing the plugin below, open a local Codex chat in the ChatGPT desktop app, select Voice, and ask it to read the Architect’s current status aloud.

### Enable Codex remote access and authorize your phone

1. On the computer running the Architect, open the ChatGPT desktop app and go to **Settings → Connections → Control this Mac** (on Windows, **Control this PC**).
2. Turn on **Allow connections** to enable host access. Some versions label this **Allow this device to be discovered and controlled**.
3. Under **Devices that can control this Mac** or **Devices that can control this PC**, select **Set up** (or **Add** for another device). Choose **Get started** if prompted. If you see **Allow devices to control this computer?**, select **Allow**.
4. Scan the desktop QR code with your phone’s camera, open it in ChatGPT, and approve the pairing using the same ChatGPT account. When the desktop shows **You’re connected**, select **Done**.
5. On the phone, open **Remote**, select the host computer, and open the Codex chat where you installed the plugin. Keep that computer awake, online, and running Codex. If it will be plugged in, you can enable **Keep this Mac awake** or **Keep this PC awake** in the same settings.

Before heading out, check that your selected chat offers Voice and can both fetch a fresh Architect reply and speak it back. Mobile Remote access and desktop Voice are documented separately; availability of that full hands-free path depends on your client. For a drive, set it up while parked and leave anything that needs an on-screen approval until you stop. [ChatGPT Work and Codex](https://help.openai.com/en/articles/20001275-chatgpt-work-and-codex) · [ChatGPT Voice](https://help.openai.com/en/articles/20001274-chatgpt-voice)

The plugin runs on the host and talks to the Architect over local MCP (Model Context Protocol). The phone doesn’t need the ZIP or a public Architect endpoint. Any status or reply you bring into the conversation becomes part of that chat’s context.

## Install the plugin

You’ll need Python 3.8 or later, a Codex CLI with the `codex plugin` command, and a running Architect. For a standard [Trusty MPM](/tools/trusty-mpm#mpm--multi-agent-project-manager) installation, run `tm fleet status --json` on the same machine. Look for the expected project directory and a live binding (`binding.ok` is `true`). If you’re setting up your first Architect, start with the [Trusty Tools installation guide](/install).

[Download Architect Communication 0.1.0 (ZIP)](/downloads/architect-communication-0.1.0.zip). Unzip it somewhere you intend to keep it. In a terminal, change to the extracted `architect-communication-plugin` directory, the one containing `README.md`, and run:

```sh
codex plugin marketplace add .
codex plugin add architect-communication@architect-local
```

Open a **new Codex chat** and ask:

> Find my local Architect and show me which decisions are waiting for me.

A working connection returns a status digest from the Architect’s intent ledger and owner queue. You can start here to find the one decision that would let a project move again.

## Use it during a project

Say you have a failing test open. Ask Codex:

> Ask the Architect whether anyone already owns this test failure. Include the test name and the error from this chat. Check for its reply.

Codex sends a question and gets a message ID. That first receipt means the question reached the inbox. The Architect may be busy. Codex can use the ID to check for a reply later without sending the question twice. When the answer arrives, you can use it alongside the test output to decide whether to investigate or coordinate with the existing owner.

For an update that can wait, say “Send the Architect an FYI that the release notes are ready for review.” An FYI waits for the next digest. Questions, blockers and completion reports wake the Architect. You choose when a project needs attention, and decisions reserved for you stay in your queue.

## How discovery works

For a standard fleet, the plugin asks Trusty MPM which supervisor is registered, checks its running session and binding, and opens that installation’s MCP server over standard input and output. There’s no project path to paste into Codex and no public listener to configure.

An independently launched Architect can advertise a compatible Unix socket in the per-user directory described in the ZIP’s README. If several instances are available, Codex lists them so you can choose. It keeps that instance ID with the message ID when checking for a reply. If discovery returns nothing, ask Codex to show the discovery notes and compare them with the output of `tm fleet status --json`.

For more on how the supervisor prioritizes work and brings decisions to you, read [The Architect](the-architect).
