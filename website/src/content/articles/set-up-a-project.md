---
title: 'Set Up a Project'
slug: set-up-a-project
summary: 'Create a project folder, start its first session, and write the CLAUDE.md file that later sessions read.'
kind: tutorial
status: draft
order: 2
---

Checked on tm 1.15.0 on macOS with Apple Silicon.

## Before You Start

You need:

- trusty-tools installed, with `tm --version` printing `trusty-mpm 1.15.0`. See [Install trusty-tools](install-trusty-tools).
- The trusty-mpm daemon running. On a Mac, the installer starts it as a service. If it is not running, `tm start` starts it.
- Claude Code (`claude`) signed in, because the session in step 3 runs it.
- A `~/projects/` folder to hold the example project.

This tutorial uses a new local folder, `demo-notes`, with no remote. A repository with a GitHub `origin` remote takes a different launch path, which this tutorial does not cover.

There is no `tm init` command. A project is set up in two parts: `tm launch` starts its first session and records the folder as a project, and the `/tm-init` skill, run inside that session, writes the instructions file.

## 1. Create the Project Folder

```bash
mkdir -p ~/projects/demo-notes && cd ~/projects/demo-notes
```

What you see

No output. Your prompt is now in `~/projects/demo-notes`.

## 2. Make It a Git Repository

```bash
git init
```

`tm launch` runs `git init` itself in a plain folder, but it refuses to do so in your home folder or in a folder that already holds other repositories. Running it yourself keeps the choice with you.

What you see

```text
Initialized empty Git repository in ~/projects/demo-notes/.git/
```

## 3. Start the First Session

```bash
tm launch
```

`tm launch` checks that the daemon is running, then copies tm's agents, skills and hooks into a `.claude` folder in the project and records the folder in tm's project registry. It starts Claude Code in a tmux session and attaches your terminal to it. The repository has no `origin` remote, so the session runs in this folder and no separate copy of the project is made.

What you see

Two notice lines, then Claude Code opens:

```text
tm: no git origin remote in '~/projects/demo-notes' — this is a local-only repository.
tm: starting the session in this checkout; no managed clone is made.
```

If the daemon is not running, `tm launch` stops before it writes anything. The error names the daemon's socket and ends with "Start it with `tm start` and retry". Run `tm start`, then run `tm launch` again.

[CONFIRM: the launch was not run, because it starts a session. The two notice lines and the description of what `tm launch` writes come from the tm 1.15.0 source, and the banner tm prints before Claude Code opens is not shown. The refusal with no daemon was run on 1.15.0.]

## 4. Write the Project Instructions

In the Claude Code session, type:

```text
/tm-init
```

`/tm-init` is a trusty-mpm skill, not Claude Code's own `/init`. It reads the repository and writes `CLAUDE.md`, the file that tells every later session how to build, test and find its way around the project. It also registers the project with the daemon and creates a `.trusty-mpm` folder for the project's local state. In an empty repository the file starts short. Run `/tm-init update` later to refresh it from what the repository holds then. On an existing `CLAUDE.md`, the skill keeps your own sections and asks before it writes.

What you see

When it finishes, `CLAUDE.md` sits in `~/projects/demo-notes`.

[CONFIRM: output not captured. The skill runs inside a session, and the check could not start one.]

## 5. Leave the Session Running

Press `Ctrl-b`, then `d`:

```text
Ctrl-b d
```

This detaches your terminal and leaves the session running. To return to it, run `tm attach ~/projects/demo-notes`.

What you see

A line from tmux saying the session was detached, then your shell prompt.

[CONFIRM: output not captured. The exact detach line and the session name it shows were not checked.]

## 6. Check the Project Is Registered

```bash
tm projects list
```

`tm projects list` prints one row per registered project: its name, then its repository, then its default branch in brackets. A project with no remote shows the folder's full path in place of a repository URL.

What you see

```text
demo-notes	~/projects/demo-notes	(main)
```

The path column shows your home folder written out in full. The branch is the default branch `git init` gave the repository, so it reads `(master)` if your git is set that way.

[CONFIRM: the row layout was read from `tm projects list` on a working install running a build newer than 1.15.0, with the project name and path replaced. The `demo-notes` row itself was not produced by a run of steps 3 and 4.]

Next: [All tutorials](/tutorials)
