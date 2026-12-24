# Prove the path on a Linux build machine with real Ergo before EC2

- **Date:** 2026-12-23
- **State:** decided

## Decision

The live proof runs on a Linux build machine with real `us.amazon.ergo-1.0` responses before any EC2 instance. The signer runs on the operator's Mac, outside the container. It reads credentials once from stdin, caps spend at 3.00 USD (reserved before each call) and has a 30-minute deadline.

## Reason

The whole path is tested with real model responses before cloud compute starts.

## Alternatives

- Test with simulated model responses. They stay useful for unit tests and do not count as acceptance.
- Run the first proof on an EC2 instance.

## Replaces

The plan's first proof on EC2. It also replaces the draft that passed session credentials into the container: the signer holds them on the operator's Mac. See [signer on the operator's Mac](2026-12-23-signer-on-operator-mac.md).
