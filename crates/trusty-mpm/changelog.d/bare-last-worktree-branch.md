Fixed

- the merged-worktree clean-up deletes the landed branch of the last worktree of a bare repository; it kept that branch before
- the merged-worktree clean-up never deletes the default branch of a bare repository (the branch its `HEAD` names), and keeps every branch when it cannot read that `HEAD`
