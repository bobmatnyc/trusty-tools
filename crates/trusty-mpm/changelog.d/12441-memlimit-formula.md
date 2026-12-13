Fixed

- `tm fleet init` recognises the `trusty-tools` skill text that gave the trusty-search `memory-limit` default as 8192 MB and the `index-memory-limit` default as `memory-limit`, so the corrected defaults (25% and 75% of host RAM, clamped) refresh an unedited copy ([#12441](https://github.com/bobmatnyc/trusty-tools/issues/12441)).
