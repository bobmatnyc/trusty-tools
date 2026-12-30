# Record every model call, and write unknown as unknown

- **Date:** 2026-12-23
- **State:** decided

## Decision

`tcode` emits an event for each model call. An unmeasured value is `"unknown"`, never 0. `cost.known_usd` is a lower bound. Each signer entry records the model it signed. `accepted` is `true`, `false` or `unknown`. Issue #14139.

## Reason

A run did not record which model served each call, and its totals could read low. The signer entry is the per-call proof of the model. A passing test does not set `accepted`.

## Alternatives

- Count a missing figure as 0.
- Take per-call data from the signer log only. It has no role or latency.

## Replaces

The normal-mode behaviour that counts a missing figure as 0.
