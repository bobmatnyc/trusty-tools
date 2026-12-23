---
title: 'Selftest fixture: daemon socket path length'
slug: tutorial-sandbox-socket-path
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Prints the byte length of the longest daemon socket path under the sandbox HOME on macOS.'
kind: tutorial
status: draft
order: 6
---

## 1. Measure the trusty-analyze Socket Path

```bash
p="$HOME/Library/Application Support/trusty-analyze/trusty-analyze.sock"
printf '%s' "$p" | wc -c | tr -d ' '
```
