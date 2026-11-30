Fixed
- A `tm launch` refused by a leftover session record now prints a delete command that runs as printed: `tm sessions delete <record id> --force`, which also ends that record's tmux session. It used to print the tmux name, which the delete rejected with `invalid session id` ([#12210](https://github.com/bobmatnyc/trusty-tools/issues/12210))
