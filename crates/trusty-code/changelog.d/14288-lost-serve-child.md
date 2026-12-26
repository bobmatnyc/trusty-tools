Fixed

- `tcode run-task` now exits with status 7 when its own `tcode serve --stdio` child dies during the run. It exited with status 3, the status of a run that ended in error, so a supervisor could not tell that the run was cut off and may be resumed. A run that errored or was cancelled, and one refused before it started, still exits with 3 ([#14288](https://github.com/bobmatnyc/trusty-tools/issues/14288)).
