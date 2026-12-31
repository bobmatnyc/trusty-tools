# Run harness and builds on one host

- **Date:** 2026-12-23
- **State:** decided

## Decision

Harness, delegation, messaging and builds run on one host: a Linux build machine for the proof, a cloud VM later. The separate build and test step runs on the same host. No Lambda work now. Offloading work to Lambda is an eventual to-do.

## Reason

Starting with the VM model needs less code. The coding container still stays small, because builds run outside it.

## Alternatives

- Offload builds or other work to Lambda.
- Build and test inside the coding container.

## Replaces

Nothing.
