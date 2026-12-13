Fixed

- The `trusty-tools` Architect skill states the trusty-search `memory-limit` default as the daemon sets it at start: 25% of host RAM, clamped to 1024-65536 MB, overridable by `TRUSTY_MEMORY_LIMIT_MB` ([#12441](https://github.com/bobmatnyc/trusty-tools/issues/12441)).
