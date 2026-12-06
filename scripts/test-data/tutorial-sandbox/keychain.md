---
title: 'Selftest fixture: Keychain and launchd stay out of reach'
slug: tutorial-sandbox-keychain
summary: 'Fixture for scripts/tutorial_sandbox_selftest.sh. Read-only probes; touches no keychain item and no launchd job.'
kind: tutorial
status: draft
order: 11
---

## 1. Probe the Keychain and launchd

```bash
if security list-keychains; then echo keychain-list-reachable; fi
security find-generic-password -s tutorial-sandbox-selftest-absent-item || echo find-generic-password-failed
if launchctl list >/dev/null; then echo launchctl-ran; fi
/usr/bin/python3 -I -c 'import ctypes, os
f = ctypes.CDLL("/usr/lib/libSystem.dylib").sandbox_check
f.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
print("job-creation-denied" if f(os.getpid(), b"job-creation", 0) else "job-creation-allowed")'
```
