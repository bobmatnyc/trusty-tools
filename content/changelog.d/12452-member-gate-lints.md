Changed

- `tm-workflow`'s "Rollup Merge" section gains a member-gate rule: before a member head is offered, it passes its rung's gate plus `scripts/member-gate-lints.sh --rung <N>`, which runs the seven CI-only lints (tmux exact-target, path-literal, teardown-guard, context-budget, engine import-path, non-exhaustive error enums, and from rung 3 the rustdoc link ratchet) ([#12452](https://github.com/bobmatnyc/trusty-tools/issues/12452)).
