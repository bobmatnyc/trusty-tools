Breaking
- `tm session delete <id> --project-dir` always asks for the typed directory name. `--yes` still parses but no longer skips the prompt, so a script that relied on it is now refused and deletes nothing. The library's `Confirmation::Yes` variant is removed ([#10992](https://github.com/bobmatnyc/trusty-tools/issues/10992))
