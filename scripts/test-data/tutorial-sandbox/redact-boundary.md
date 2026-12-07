---
title: 'Selftest fixture: redaction at the truncation boundary'
slug: tutorial-sandbox-redact-boundary
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Needs --pass-env GH_PAT --pass-env FAKE_API_TOKEN and a small --max-output.'
kind: tutorial
status: draft
order: 10
---

## 1. Print a Passed Value Whose Name Is Not Secret-Shaped

```bash
echo "pat: $GH_PAT"
```

## 2. Print Both Values Across the Truncation Boundary

```bash
for i in $(seq 1 40); do printf 'x%s' "$FAKE_API_TOKEN"; done
echo
for i in $(seq 1 40); do printf 'y%s' "$GH_PAT"; done
echo
```
