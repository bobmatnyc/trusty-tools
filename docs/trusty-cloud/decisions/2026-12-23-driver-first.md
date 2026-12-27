# Control a run with a driver first

- **Date:** 2026-12-23
- **State:** decided

## Decision

A driver script comes first, with the verbs `start`, `watch`, `send`, `stop`, `follow-up`, `finalize`, `status` and `teardown`. Daemon verbs come later.

## Reason

It needs one script and no service or open port.

## Alternatives

- A `tcode serve` daemon on the VM with `session send` and `session run` verbs, now.
- A `tcode-remote` runtime in trusty-mpm.
- Wait for a multi-node design.

## Replaces

Nothing. Accepted limit: the session dies if the connection to it drops.
