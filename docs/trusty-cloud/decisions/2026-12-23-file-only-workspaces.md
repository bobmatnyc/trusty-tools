# File-only workspaces

- **Date:** 2026-12-23
- **State:** open

## Decision

Not decided. The candidate: a worker holds only the files it edits, leaves the rest on GitHub, and builds run from the combined branches. A read-only estimate comes first.

## Reason

Less to transfer and store on a worker. No measurement exists.

## Alternatives

A git partial clone with sparse checkout; a full checkout.

## Replaces

Nothing.
