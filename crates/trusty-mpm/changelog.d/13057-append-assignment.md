Fixed
- The GP-006 trust-anchor guard refuses a write through a name whose first assignment is `NAME+=`: `PWD+=/.trusty-mpm; cp /tmp/evil $PWD/config.toml` from the home directory no longer writes the trust anchor unchecked ([#13057](https://github.com/bobmatnyc/trusty-tools/issues/13057))
