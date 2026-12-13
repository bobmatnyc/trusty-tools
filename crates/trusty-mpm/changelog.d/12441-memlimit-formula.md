Fixed

- `tm fleet init` recognises the `trusty-tools` skill text that gave the trusty-search `memory-limit` default as 8192 MB, so the corrected default (25% of host RAM, clamped) refreshes an unedited copy ([#12441](https://github.com/bobmatnyc/trusty-tools/issues/12441)).
