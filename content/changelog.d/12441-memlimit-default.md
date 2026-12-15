Fixed

- The `trusty-tools` Architect skill states the trusty-search memory defaults as the daemon sets them at start: `memory-limit` is 25% of host RAM, clamped to 1024-65536 MB, overridable by `TRUSTY_MEMORY_LIMIT_MB`; `index-memory-limit` is 75% of host RAM, clamped to 2048-98304 MB and never below `memory-limit`, overridable by `TRUSTY_INDEX_MEMORY_LIMIT_MB` ([#12441](https://github.com/bobmatnyc/trusty-tools/issues/12441)).
