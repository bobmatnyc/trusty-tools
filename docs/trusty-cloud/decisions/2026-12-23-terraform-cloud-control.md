# Control the cloud with Terraform only

- **Date:** 2026-12-23
- **State:** decided

## Decision

All cloud control is Terraform: plan, apply and destroy. State is kept per run in the run directory. Teardown is destroy plus a check that nothing with the run tag is left. A read-only plan is preparation. Apply, assume-role and model calls need a GO.

## Reason

Each run has its resources listed before anything is created, and one command removes them.

## Alternatives

Create and delete resources one by one with a launcher script.

## Replaces

The plan's hand-written create and delete steps.
