Fixed
- The doc-store walk (`build::docstore::scan`, `scan_excluding`) prunes a
  dot-directory below the root before entering it
  ([#12719](https://github.com/bobmatnyc/trusty-tools/issues/12719)). It used
  to read every hidden tree, such as `.claude/worktrees`, and drop its files
  one by one. The ingested files are unchanged; the root is never pruned. An
  exclude pattern no longer counts a name found inside a hidden tree.
