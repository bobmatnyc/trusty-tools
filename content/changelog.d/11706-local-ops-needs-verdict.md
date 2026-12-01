Changed

- The `local-ops` agent ends its turn with `NEEDS: <verdict> from <session>` when a step waits on a verdict another session owes, instead of waiting on it silently ([#11706](https://github.com/bobmatnyc/trusty-tools/issues/11706)).
