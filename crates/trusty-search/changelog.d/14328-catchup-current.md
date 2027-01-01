Fixed

- The start-up catch-up no longer records a commit as indexed while a changed
  file stays unindexed. A file it cannot read now counts as failed instead of
  skipped. A file it cannot prove deleted, for example because the index root
  went away after `git diff`, keeps its chunks and counts as failed. An index
  rooted in a repository subfolder now gets the changes under that folder. In
  each failed case the commit is not stamped, so the next start retries
  (Refs #14328).
