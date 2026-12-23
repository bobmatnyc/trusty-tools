---
title: 'Selftest fixture: temp files the way the installer makes them'
slug: tutorial-sandbox-mktemp
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Mirrors the mktemp calls in install.sh.'
kind: tutorial
status: draft
order: 6
---

## 1. Make a Temp File and a Temp Folder

```bash
f="$(mktemp 2>/dev/null || mktemp -t trusty-releases)"
d="$(mktemp -d 2>/dev/null || mktemp -d -t trusty-install)"
echo made-temp-file-and-folder
rm -f "$f"
rmdir "$d"
```
