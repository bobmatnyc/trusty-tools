Fixed
- a second install no longer rewrites the agent and skill ownership manifests: both serialize their entries in sorted order, and `atomic_write` skips the write when the file already holds the same bytes and mode (refs [#12443](https://github.com/bobmatnyc/trusty-tools/issues/12443))
