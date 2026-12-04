Documentation
- After upgrading from 1.x, run `tm doctor`, and `tm doctor --fix` if the launchd row `launchd_addr_flag` is red: a `com.trusty.mpm` plist written by hand for 1.x still passes `--addr`, and the fix removes it. A fresh install writes no such plist and leaves the row green; a test now pins that. The README's launchd example no longer passes `--addr` (#12468).
