Fixed

- `tm session decommission-ephemeral` no longer stops a `tcode-micro` run that is still in progress ([#13927](https://github.com/bobmatnyc/trusty-tools/issues/13927)). An active or provisioning micro session whose tmux session is live is skipped; a micro session whose tmux session cannot be checked is skipped too, and the sweep goes on; a finished micro session, or one whose tmux session is gone, is still torn down. Other ephemeral sessions are swept as before.
