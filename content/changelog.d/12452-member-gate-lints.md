Changed

- `tm-workflow`'s "Rollup Merge" section gains a member-gate rule: before a member head is offered, it passes its rung's gate plus `scripts/member-gate-lints.sh --rung <N>`, which runs the CI-only tmux exact-target, path-literal and (from rung 3) rustdoc link lints ([#12452](https://github.com/bobmatnyc/trusty-tools/issues/12452)).
