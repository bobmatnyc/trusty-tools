---
title: "trusty-summarizer: Read the Part You Need"
slug: trusty-summarizer
summary: "trusty-summarizer gives coding agents a fast outline, summary and keyword lookup for a long file, so they read the part they need instead of the whole document. Coming with 2.0.0."
kind: feature
status: draft
coming: "2.0.0"
author: Bob Matsuoka
---

An agent that opens a 60-page PDF to answer one question has loaded 59 pages it didn't need. Every one of those pages costs tokens, and the answer is no better for them.

trusty-summarizer gives agents a fast, low-inference outline, summary and keyword lookup for a file, so they read the part they need instead of the whole document. It is coming with trusty-mpm 2.0.0. This article covers what it does, how to try the early build, and where it stops.

## Who It Is For

It is built for coding agents. The reader of its output is a model, not a person scrolling a page. If you run agents that keep running into long specs, reports and logs, this is aimed at you.

An optional Claude Code hook steers an agent to the outline, find and read commands for long documents. The hook is opt-in: you register it yourself. trusty-mpm's health check reports whether trusty-summarizer is installed.

## What It Does

Four commands carry most of the work: summarize, find, read and size. A usage log and a miss log sit alongside them.

- **summarize** returns a short summary and an outline with line ranges.
- **find** looks up a term and tells you where it appears.
- **read** returns only the line range you ask for.
- **size** gives a token estimate, so you can decide whether the file is worth the tool at all.

It reads text, Markdown and source code directly. PDF, Word, PowerPoint, HTML and email go through a converter worker. By default it runs locally with no model call, so there is no per-file inference bill and no network round trip.

## The One Task It Does Best

Finding where in a long document the answer lives, then reading only those lines.

Ask it for the outline of a 60-page PDF. Run `find` for a term. Then run `read --lines 12-40`. That is three cheap calls instead of loading the whole file.

In one internal test of 63 questions, it matched full-document accuracy at roughly a quarter of the tokens on long non-Markdown files. That was an early, small internal test, so treat the numbers as indicative.

The rule of thumb: under about 15,000 tokens, just read the file. The outline earns its keep on long documents.

## How to Try It

trusty-summarizer is at version 0.2.0 and is pre-release. It is not yet published on crates.io, and there is no prebuilt download yet. Don't run `tctl install trusty-summarizer` expecting it to work today.

For early access, you can build the command-line tool from the repository:

```sh
cargo install --git https://github.com/bobmatnyc/trusty-tools --rev 3d3c9e2206 trusty-summarizer --locked
```

[CONFIRM: the early-access install command has not been compiled by the writer; confirm it builds before this goes out.]

That gives you the CLI alone, without the PDF and Office worker. Then:

```sh
trusty-summarizer --version
trusty-summarizer size notes.md
trusty-summarizer summarize notes.md
```

Run `size` for a token estimate, then `summarize`. There is nothing to install as a daemon. The first call starts a background helper that exits by itself after ten idle minutes.

For the supported route, wait for 2.0.0. It is coming with trusty-mpm 2.0.0.

## Limits

- The no-model summary picks existing sentences from the document. It does not paraphrase.
- Token counts are estimates.
- Classification is off until you configure it.
- Excel files are not supported yet.
- PDF and Office conversion needs a separate worker build, which is not in the early-access install above.
- The measurements come from a small internal test. Treat them as a reason to try it on your own documents, not as a guarantee.

## What Is Coming

A packaged PDF and Office converter is planned for 2.0.0, along with the release and installer. Better PowerPoint table handling is on the backlog, not scheduled.

[CONFIRM: any user or adoption count. The facts file has none, so none is claimed.]

## Where to Go Next

- The crate: [trusty-summarizer on GitHub](https://github.com/bobmatnyc/trusty-tools/tree/main/crates/trusty-summarizer)
- The README, with the full command reference: [README](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-summarizer/README.md)
- The design plan: [summarizer plan](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/summarizer/2026-11-14-trusty-summarizer-plan.md)
- A sample configuration: [config.example.toml](https://github.com/bobmatnyc/trusty-tools/blob/main/crates/trusty-summarizer/config.example.toml)

If your agents spend tokens on documents they only need a page of, this is the tool to watch for 2.0.0.
