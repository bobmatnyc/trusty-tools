Changed
- The `tm-cli-operations` skill gives one restart for the launchd-owned daemon: unload the job, wait for it to exit, then load it. It no longer names `kickstart -k` as the recipe ([#13473](https://github.com/bobmatnyc/trusty-tools/issues/13473)).
