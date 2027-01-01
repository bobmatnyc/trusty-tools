Fixed

- The merged-PR reclaim and the orphan worktree sweep no longer remove a worktree that is, or holds, the `cwd` of a live (`active` or `provisioning`) session record, also when the record has no `workspace_path`, as an adopted pane's record has. A `cwd` at a project root does not block the worktrees under it. When the session store cannot be loaded, or a live record's `cwd` is not an absolute path, both sweeps keep every worktree; the reclaim outcome and the orphan sweep's new `kept_live_cwd` list say why (closes [#12224](https://github.com/bobmatnyc/trusty-tools/issues/12224))
