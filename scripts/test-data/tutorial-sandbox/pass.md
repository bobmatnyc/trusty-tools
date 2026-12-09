---
title: 'Selftest fixture: passing steps'
slug: tutorial-sandbox-pass
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 1
---

Checked on tm n/a.

## Before You Start

Nothing. This file is a selftest fixture, not a published tutorial.

## 1. Create the Folder

```bash
mkdir -p ~/projects/demo-notes && cd ~/projects/demo-notes
export DEMO_NOTE=shared-state
```

What you see

```text
touch "$HOME/text-block-ran"
```

## 2. Use the State From Step 1

```bash
test "$(pwd)" = "$HOME/projects/demo-notes"
test "$DEMO_NOTE" = shared-state
echo "state carried: $DEMO_NOTE in $(basename "$(pwd)")"
```

## 3. Run the Platform Step

On Linux:

```bash
touch "$HOME/linux-block-ran"
```

On macOS:

```bash
touch "$HOME/mac-block-ran"
```

## 4. List the Home Folder

```bash
ls -a "$HOME"
```

Next: [All tutorials](/tutorials)
