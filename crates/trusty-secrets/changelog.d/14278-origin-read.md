Changed

- The `origin` remote that names a project is read from the checkout's own git settings: `.git/config`, a file it includes, and a worktree's `config.worktree`. A checkout without one uses its `trusty.secrets.repo`, as documented. Only git's "not set" answer means that a setting is absent; any other failed read is `project_unresolved`. Reading the origin needs git 2.26 or later.
