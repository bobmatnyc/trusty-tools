---
title: 'Selftest fixture: a background child that ignores TERM'
slug: tutorial-sandbox-bg-child
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Needs --pass-env TS_SELFTEST_MARKER.'
kind: tutorial
status: draft
order: 9
---

## 1. Start a Child That Ignores TERM

The step waits until the child has set its trap, so a TERM sent the moment
the step ends cannot win the race.

```bash
bash -c 'trap "" TERM; : >"$HOME/bg-child-ready"; while :; do sleep 1; done' "$TS_SELFTEST_MARKER" &
while [ ! -e "$HOME/bg-child-ready" ]; do sleep 0.1; done
echo started-background-child
```
