Fixed

- The `tm statusline` savings segment reads `💸off` when the automatic Bash rewrite (`TRUSTY_MPM_BASH_REWRITE`) is off and the session has no savings rows of its own, instead of `💸—` or a figure from another session. A linked session's figure shows only when its newest row is at most 12 hours old, so a restart still shows the earlier figure and a months-old one no longer does ([#14766](https://github.com/bobmatnyc/trusty-tools/issues/14766)).
