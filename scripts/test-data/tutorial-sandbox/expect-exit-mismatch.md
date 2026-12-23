---
title: 'Selftest fixture: a step that exits other than declared'
slug: tutorial-sandbox-expect-exit-mismatch
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 16
---

## 1. Declared 1, Exits 0

<!-- tutorial-exit: 1 -->
```bash
echo mismatch-ran
```

## 2. Never Reached

```bash
touch "$HOME/step-2-ran"
```
