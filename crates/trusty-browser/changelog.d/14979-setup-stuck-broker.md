Changed

- `trusty-browser setup` restarts its own broker once when that broker gives no usable answer and started before the program file was last replaced. A current one, one that is not its own launchd job, and one of unknown age are left alone, and the message names a command that restarts the broker. The final check also waits for Chrome when an earlier command restarted the broker just before, as `tctl install` and `tctl upgrade` do (#14979)
