# Build directed mode first; reserve hive

- **Date:** 2026-12-23
- **State:** decided

## Decision

Directed mode is built first. `factory` and `hive` are reserved `run.mode` values for a later design. No producer writes them.

## Reason

Directed mode drives one remote harness. It adds no second trusty-mpm node and needs no multi-node design.

## Alternatives

- A multi-node trusty-mpm with a gateway, registry and broker. It needs a design document and approval first.
- A `tcode-remote` runtime in trusty-mpm. It needs trusty-mpm work.

## Replaces

Nothing.
