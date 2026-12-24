# Run the micro coder under a normal PM

- **Date:** 2026-12-23
- **State:** decided

## Decision

A normal PM delegates to a micro coder through `delegate_to_agent`, in the same session and process. The coder has one sandboxed `bash`. Sessions are not split. Issue #14138.

## Reason

Delegates already share events, the cancel flag and accounting. Separate sessions need a spawn tool, result collection, cancel propagation, send routing and per-task work roots.

## Alternatives

- A normal PM that spawns separate, scoped micro sessions.
- A run with a regular coder. It does not test the micro coder.

## Replaces

Nothing. Today a micro run is solo. Separate work roots are added only if coders must run in parallel.
