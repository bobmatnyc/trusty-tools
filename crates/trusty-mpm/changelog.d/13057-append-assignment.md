Fixed
- The GP-006 trust-anchor guard now reads `NAME+=value` as `NAME=${NAME}value`, so an append to the value a variable already holds is refused wherever the plain form is: `PWD+=/.trusty-mpm; cp /tmp/evil $PWD/config.toml` from the home directory no longer writes the trust anchor unchecked ([#13057](https://github.com/bobmatnyc/trusty-tools/issues/13057))
