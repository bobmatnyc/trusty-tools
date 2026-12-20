Fixed

- The trust-anchor guard judges a relative write in every directory the command names for it: a `cd` or `pushd` target, and the directory option of `env` (`-C`) and `sudo` (`-D`). A directory option with a value the guard cannot read is an unknown directory, where a protected name is refused; so is a target with more values than the guard resolves, which no longer refuses the command by itself. `cp` to "." under a directory option with a HOME fallback is refused, as it is after a `cd`
- The trust-anchor guard refuses a write through a variable whose first assignment in the command is `+=`; the refusal names the form that passes (assign with `=` first)
- `tm hook --pm-guard` and `tm hook --egress-guard` bound the work they spend on one call and refuse a command that needs more, under GP-004, in every session
- `tm hook --pm-guard` refuses a command, under GP-004 and in every session, when its 8 s deadline passes during a step it counts as reading the text of the command and those steps took at least half of that time; the refusal says to run the command again or split it. Every other deadline keeps its answer, so this is no promise for every input
