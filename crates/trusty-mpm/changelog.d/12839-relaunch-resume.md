Fixed
- `tm fleet relaunch` with no `tm-architect` tmux session now resumes the stopped Architect record of the same directory through the daemon's resume route, as `tm launch` does, instead of refusing; with no record to resume it still refuses and names `tm fleet init` (owner ruling D86, [#12839](https://github.com/bobmatnyc/trusty-tools/issues/12839)).
