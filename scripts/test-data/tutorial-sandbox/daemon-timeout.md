---
title: 'Selftest fixture: a step times out while a detached daemon runs'
slug: tutorial-sandbox-daemon-timeout
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh.'
kind: tutorial
status: draft
order: 19
---

## 1. Start a Daemon

A stub daemon in its own session, so the runner's process-group kill misses it, with its working directory under the root.

```bash
perl -MPOSIX -e 'POSIX::setsid() or die; chdir $ENV{HOME} or die; sleep 60' "$TS_SELFTEST_MARKER" </dev/null >/dev/null 2>&1 &
echo "stub-daemon-pid $!"
```

## 2. Hang

```bash
sleep 30
```
