Changed

- A project directory must belong to an ordinary git checkout: the nearest directory at or above it with a `.git` entry is its checkout, and git must agree. Any other directory is refused with `project_unresolved`. Clones, subdirectories, linked worktrees, submodules and `trusty.secrets.repo` work as before.
