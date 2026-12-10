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
echo declared-ran
sh -c 'exit 1'
echo after-the-declared-exit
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
echo session-carried-on
```
