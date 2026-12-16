Changed
- The shipped crate source carries no internal task ids or dated rulings; comments now cite issues. The leak baseline keeps only four `src` rows, all for false positives: product paths and a GitHub scp URL in tests, and a `.local` field access. No runtime output changes (#13567).
