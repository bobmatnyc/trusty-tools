Fixed

- `linux_lifecycle`'s `/proc` scan no longer fails `start`, `stop` or `restart` with `InstanceUnreadable` when a matching process exits mid-scan: the kernel makes an exiting process's `environ` root-owned, and a denied `environ` read whose process has released its address space now counts as not running. An undumpable live process still fails closed (#12238)
