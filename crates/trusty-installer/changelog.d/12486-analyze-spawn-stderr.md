Fixed
- `tctl status` and `verify` now show why an on-demand trusty-analyze failed to start: the probe-failure reason carries the stderr the child wrote to its log during that attempt, and `tctl status` prints it under the member row and as `detail` in `--json` (#12486).
