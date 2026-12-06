---
title: 'Selftest fixture: secret redaction'
slug: tutorial-sandbox-redact
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Needs --pass-env FAKE_API_TOKEN.'
kind: tutorial
status: draft
order: 4
---

## 1. Print a Passed Token

```bash
echo "passed: $FAKE_API_TOKEN"
```

## 2. Export and Print a New Secret

```bash
export LATE_SECRET=late-secret-value-123
echo "late: $LATE_SECRET"
```
