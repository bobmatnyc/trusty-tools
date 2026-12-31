Added
- `bundle::tree::read_tree` reads every concept under a bundle root without writing, taking a lock or following a link, and counts each skipped path by reason. `format::search_fold` folds case and accents for search, and `bundle::graph::edges` returns one entity's relationship edges ([#14392](https://github.com/bobmatnyc/trusty-tools/issues/14392))
