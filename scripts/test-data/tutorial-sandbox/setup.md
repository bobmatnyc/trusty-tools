---
title: 'Selftest fixture: sandbox setup stand-ins'
slug: tutorial-sandbox-setup
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 17
---

## 1. Hand-Run Step

<!-- tutorial-skip: live session -->
```bash
exit 7
```

<!-- tutorial-setup: stand-in for step 1 -->
```bash
touch "$HOME/setup-ran"
export SETUP_RAN=yes
```

<!-- tutorial-exit: 1 -->
<!-- tutorial-setup: stand-in that exits 1 -->
```bash
false
```

## 2. Uses the Setup

```bash
test -e "$HOME/setup-ran"
test "$SETUP_RAN" = yes
echo setup-state-carried
```
