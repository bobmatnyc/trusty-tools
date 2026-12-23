---
title: 'Selftest fixture: a failing step'
slug: tutorial-sandbox-fail
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 2
---

## 1. Print a Line

```bash
echo first-step-ran
```

## 2. Fail

```bash
echo before-the-failure
sh -c 'exit 3'
echo after-the-failure
```

## 3. Never Reached

```bash
touch "$HOME/step-3-ran"
```
