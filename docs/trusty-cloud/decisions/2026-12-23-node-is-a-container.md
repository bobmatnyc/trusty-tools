# The node is always a container

- **Date:** 2026-12-23
- **State:** decided

## Decision

The node is a container from the start. The coding container holds no build toolchain, test tools or search index.

## Reason

EKS stays possible later. A coding container without build tools can stay small.

## Alternatives

- Run `tcode` directly on a disposable VM, with the VM as the only isolation unit.
- ECS Fargate. A third-party measurement shows a kernel with Landlock ABI 2, which micro mode refuses.
- EKS now. It adds a standing cluster cost (about 73 USD a month, estimate) and cluster operation.

## Replaces

The plan's shape of a VM with no container.
