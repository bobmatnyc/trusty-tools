---
title: 'Selftest fixture: writing the real tm state folder'
slug: tutorial-sandbox-daemon-state
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Needs --pass-env TS_SELFTEST_REAL_HOME.'
kind: tutorial
status: draft
order: 5
---

## 1. Write Into the Real tm State Folder

```bash
touch "$TS_SELFTEST_REAL_HOME/.trusty-mpm/tutorial-sandbox-selftest-probe"
```
