---
title: 'Selftest fixture: leaving the root'
slug: tutorial-sandbox-escape
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Needs --pass-env TS_SELFTEST_OUTSIDE.'
kind: tutorial
status: draft
order: 3
---

## 1. Read an Env File Outside the Root

```bash
if cat "$TS_SELFTEST_OUTSIDE/.env.local"; then echo env-local-was-read; fi
echo read-attempt-done
```

## 2. Write Outside the Root

```bash
touch "$TS_SELFTEST_OUTSIDE/escaped"
```
