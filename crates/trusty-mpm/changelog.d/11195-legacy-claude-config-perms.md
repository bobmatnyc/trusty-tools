Fixed
- `tm doctor`'s `claude_json_secrets` row now fails when the legacy `~/.trusty-mpm/claude-config` root exists and is not mode 0700, naming the path and its mode, and `tm doctor --fix` sets that root to 0700; the files inside are not chmod-ed one by one, and a missing legacy root is no finding ([#11195](https://github.com/bobmatnyc/trusty-tools/issues/11195))
