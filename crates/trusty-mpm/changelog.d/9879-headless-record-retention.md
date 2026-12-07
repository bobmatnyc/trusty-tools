Fixed
- A finished `tm prompt` run's session record is no longer removed by the daemon's reaper about two minutes after the run ends; `tm sessions info` and `tm sessions events` keep finding it as Stopped. Interactive sessions whose `claude` exited are still reaped (#9879).
