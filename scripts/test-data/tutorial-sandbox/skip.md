---
title: 'Selftest fixture: steps run by hand'
slug: tutorial-sandbox-skip
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 16
---

## 1. Run Before the Hand-Run Step

```bash
echo before-skip
```

## 2. Hand-Run Step

<!-- tutorial-skip: hand-run on macOS, transcript below -->
```bash
touch "$HOME/skipped-step-ran"
export SKIPPED_STEP_RAN=yes
exit 7
```

On macOS:

<!-- tutorial-skip: live session -->
```bash
touch "$HOME/skipped-mac-step-ran"
```

## 3. The Session Carries On

```bash
test ! -e "$HOME/skipped-step-ran"
test ! -e "$HOME/skipped-mac-step-ran"
test -z "${SKIPPED_STEP_RAN:-}"
echo skip-side-effect-absent
```
