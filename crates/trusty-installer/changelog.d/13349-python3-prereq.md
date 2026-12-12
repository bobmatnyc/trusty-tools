Fixed

- `tctl install` now checks for python3 3.9 or newer before it installs anything when trusty-mpm is selected and the service step runs. `tm fleet init` creates the Architect's Intent Ledger with python3, so a host without it used to get every binary placed and then fail in that step. A missing or older python3 now stops the install with one line naming python3 and how to install it, exit 3, and nothing placed; a python3 that does not answer within 10 s stops it the same way (#13349).
