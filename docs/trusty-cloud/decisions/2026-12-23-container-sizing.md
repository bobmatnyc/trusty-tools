# Coding container size

- **Date:** 2026-12-23
- **State:** open

## Decision

Not decided. Measure peak memory, CPU, throttling and latency on the live run, with a limit high enough that the run cannot fail on size. Then report the smallest size the measurements support, with headroom. Try 0.5 vCPU / 1 GiB, then 0.25 vCPU / 512 MiB, by offline replay only, and only if the peak allows it.

## Reason

Builds run outside the container, so it may be small. No measurement exists.

## Alternatives

Choose a size before measuring.

## Replaces

Nothing.
