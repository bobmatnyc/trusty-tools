Fixed
- A finished `tm prompt` run's session record is no longer removed by the daemon's reaper about two minutes after the run ends; `tm sessions info` and `tm sessions events` keep finding it as Stopped. The daemon keeps the records of the 256 most recent finished runs; an older run's record is reaped like any other session's. Interactive sessions whose `claude` exited are still reaped (#9879).
