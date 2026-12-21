Fixed

- `tctl install` now exits 3 before placing any binary when trusty-mpm is selected, the service step runs, and git is still missing after the prerequisite phase. It prints one line naming git and how to install it. Before, it placed every binary and then `tm fleet init` failed at `git init` with exit 1 (#14000).
