---
title: "Trusty Cloud: A Coding Task in a Disposable Environment"
slug: trusty-cloud
summary: "Trusty Cloud is a proof of concept that runs a Trusty Code session in a throwaway container, with model credentials kept outside it. Here is what ran and what is still planned."
kind: guide
status: ready
date: 2026-12-29
author: bobmatnyc
---

Trusty Cloud is a harness that runs a coding session on a remote node. The engine is [Trusty Code](trusty-code) (`tcode`) on Amazon Bedrock, using the Ergo model `us.amazon.ergo-1.0`. You hand it a repository, a commit, a task and a test command. You get back a patch and a test result.

It is a proof of concept, made of [scripts in the trusty-tools repository](https://github.com/bobmatnyc/trusty-tools/tree/main/scripts/trusty-cloud). The node in the proof is a Linux build machine, not a cloud VM.

The goal is coding tasks at 30% of the cost of Claude. That is a target. No run has measured the ratio.

## How a Task Runs

A driver called `tc-run` runs on the operator's Mac.

1. It starts a container on the node and puts the pinned commit in it.
2. A Trusty Code project manager (PM) receives the task and delegates to workers. Each worker is a coder with one sandboxed `bash` tool.
3. While it runs, you can watch events, send a steering message, send a follow-up or stop the run. A steering message reaches the PM at its next turn.
4. When the work is done, the driver saves the patch, tests it, removes the containers and ends the signer.

The coding container holds the agents and the edited files. It has no build toolchain, test tools or search index. The sandbox needs Linux kernel 6.2 or later with Landlock. It limits writes only: the shell can still read what its user can read and use the network, so that user must be able to reach no secret.

## Credentials Stay Outside the Container

A small program called the signer runs on the operator's Mac. It reads AWS credentials once from standard input and keeps them in memory.

The container signs its Bedrock requests with placeholder keys and sends them through an SSH reverse tunnel. The signer drops that signature, signs them again and forwards them to Bedrock. The container holds only placeholder keys. The signer accepts calls for one model in one region, so the rest of what the AWS profile allows stays out of reach.

The reasoning is in the [decision to run the signer on the operator's Mac](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/trusty-cloud/decisions/2026-12-23-signer-on-operator-mac.md).

## Budget and Deadline

The signer caps model spend at 3.00 USD. Before it sends a call, it reserves the worst-case cost of that call, and it refuses a call that could pass the cap. It also has a hard deadline of at most 30 minutes. The run has its own deadline, at most 30 minutes too.

The cap covers model calls. It does not cover the cost of the host.

## The Patch and Its Verification

The result is a diff against the pinned commit. The test command does not run in the coding container. It runs in a second container on the node, on the pinned commit plus the patch. The run records the exit code and the tree ids, and writes a result file with turns, tokens, time and cost. A value that was not measured is written as `unknown`. The host cost is the exception: it is recorded as a fixed 0.0, because the node is an owned machine.

The driver also copies the change out of the container while the run is alive, in case the final save fails. Read the patch before you use it.

## What the Proof of Concept Did

**Two paid runs with the real model, on 24 December 2026,** used one small task on a public repository. They ran an earlier version of the scripts, before runs ended by themselves. The first failed: the PM reached its turn limit. The second completed. The returned patch passed four acceptance checks and 79 tests, and a steering message sent during the run is in the patch. The workers could not run tests themselves, because the coding image lacked the tools. Long tasks are untested. The [run record](https://github.com/bobmatnyc/trusty-tools/issues/14140) has the details.

**Cleanup was checked on 29 December 2026** on the same kind of node, with a fake model service and no paid calls ([pull request 14638](https://github.com/bobmatnyc/trusty-tools/pull/14638)). The six cases were an operator stop, a signer that had already ended, a deadline, a missing reply, a failed mode check and a killed driver process.

- In the five cases other than the kill, the containers were gone before the deadline and no new model call arrived after the stop.
- The signer was gone in all six. In the signer case the check had ended it itself. In the kill case it lived until the check ran `tc-run cleanup`.
- In the kill case the test container and the forwarder container ended by their own time limit, just after the deadline. Whether model calls stop after such a kill was not tested.
- Two small build metadata files stayed on the node. The build cache was not inspected.

These checks made the saving of the patch hang on purpose in the five cases. They did not cover a normal, successful finish.

**Cleanup after a crash is not automatic.** If the driver is killed, someone has to run `tc-run stop`, `teardown` or `cleanup`. Until then, the signer refuses new calls 30 minutes after its start (time asleep does not count), and each container has its own time limit. The SSH tunnel and the run folder on the node have no limit. This gap is [open as issue 14692](https://github.com/bobmatnyc/trusty-tools/issues/14692).

## What Is Planned

None of these works today:

- Running on a cloud VM. Where the signer would run then, and how the VM would enforce its deadline without the driver, are not decided.
- Cleanup after a crash with nobody acting.
- Session templates, and Claude Code as a second engine. Neither is decided.
- A measured host cost. The result file already has separate fields for model and compute cost, but the compute cost is a fixed 0.0.

Private repositories are untested. The proof used a public one.

## Where to Go Next

- Read the [Trusty Cloud design](https://github.com/bobmatnyc/trusty-tools/blob/main/docs/trusty-cloud/README.md). Parts of its status section are older than the merged scripts.
- Read the [`tc-run` documentation](https://github.com/bobmatnyc/trusty-tools/blob/main/scripts/trusty-cloud/README.md) for current behaviour, and the [signer documentation](https://github.com/bobmatnyc/trusty-tools/blob/main/scripts/trusty-cloud/signer/README.md) for the budget rules.
