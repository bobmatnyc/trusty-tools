# EKS on demand

- **Date:** 2026-12-23
- **State:** open

## Decision

Not decided. The candidate: one Kubernetes Job per session, records outside the container, workers that scale to zero. Idle node time is to be measured.

## Reason

The container node keeps this possible.

## Alternatives

Stay with one VM per session.

## Replaces

Nothing.
