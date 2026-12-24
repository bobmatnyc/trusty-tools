# Run the signer on the operator's Mac

- **Date:** 2026-12-23
- **State:** decided

## Decision

For the live proof, the signer runs on the operator's Mac. The coding container on the Linux build machine reaches it through an ssh reverse tunnel opened from the Mac. The build machine's end is bound so that only the coding container can reach it. No credential goes to the build machine. If the tunnel drops, the run fails the same way as when the signer dies.

## Reason

The cloud credentials stay on the operator's Mac.

## Alternatives

Run the signer on the build machine and send the credentials there.

## Replaces

The placement of the signer on the build machine, outside the coding container.
