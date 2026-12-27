Fixed
- The `git-workflow` disposable-clone recipe stops when its clone fails. It used to go on and run the revert in the agent's own worktree. It now follows the scratch-git rule: `set -euo pipefail`, `GIT_ALLOW_PROTOCOL=file`, and absolute paths in place of `cd`, including for the gate ([#14174](https://github.com/bobmatnyc/trusty-tools/issues/14174)).
