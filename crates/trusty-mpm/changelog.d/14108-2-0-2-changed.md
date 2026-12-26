Changed

- git calls ignore a bare repository that is found only by its directory; this needs git 2.38 or later, and tm says so once per command or daemon start when git is older
- a worktree is kept when git answers with an error, and a repository without a `.git` entry never reads as "no repository" before a removal
