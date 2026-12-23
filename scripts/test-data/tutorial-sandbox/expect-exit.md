---
title: 'Selftest fixture: steps that declare their exit'
slug: tutorial-sandbox-expect-exit
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 15
---

## 1. Exit 1 as Declared

<!-- tutorial-exit: 1 -->
```bash
mkdir -p ~/declared-dir && cd ~/declared-dir
export DECLARED_VAR=declared-state
echo declared-ran
sh -c 'exit 1'
```

## 2. Either Exit, Exporting a Secret

On macOS:

<!-- tutorial-exit: 0,75 -->
```bash
export LATE_DECL_SECRET=late-decl-secret-123
echo "$LATE_DECL_SECRET"
```

## 3. The Session Carries On

```bash
test "$(pwd)" = "$HOME/declared-dir"
test "$DECLARED_VAR" = declared-state
echo "session-carried-on: $DECLARED_VAR in $(basename "$(pwd)")"
```
