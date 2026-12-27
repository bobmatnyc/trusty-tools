Added
- `BASE-AGENT.md` gains the scratch-git rule: a scratch git script starts with `set -euo pipefail` and `export GIT_ALLOW_PROTOCOL=file`, uses `git -C <absolute path>` in place of `cd`, and sets its identity only in environment variables, never with `git config` ([#14174](https://github.com/bobmatnyc/trusty-tools/issues/14174)).
