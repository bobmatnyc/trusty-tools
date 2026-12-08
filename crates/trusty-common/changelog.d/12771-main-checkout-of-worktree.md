Added
- `index_id::main_checkout_of_worktree` maps a linked worktree's `.git` file to its main checkout without the `palace-resolve` feature. It moved from `palace_resolve`, whose `find_project_root` now calls it; that function's behaviour is unchanged (#12771).
