Added
- `tm channels routes list` prints the channel routing table in effect: each route, each project route file and its state, and every finding (#10119).
- `tm channels routes add` and `tm channels routes remove` edit a project's `.trusty-channels/routes.toml` only on a branch other than the default one, so a change takes effect only after the owner merges its PR. Each change is validated and logged to `channels/audit.jsonl` with who and when before it is written; a change that cannot be logged is not written (#10119).
