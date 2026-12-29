Fixed

- `tm sessions stop <name>` stops the live session when decommissioned, deleted or stopped records share its name. Before, it could pick a tombstone and fail with a 409 while the live session kept running. The other session verbs that take a name (`resume`, `restart`, `rename`, `send`, `activity`, `info`, `output` and more) follow the same rule. A name that several live sessions share is now refused with the full id of each, and a tombstone is still reachable by its exact id where the verb allowed it (Refs [#14104](https://github.com/bobmatnyc/trusty-tools/issues/14104)).
