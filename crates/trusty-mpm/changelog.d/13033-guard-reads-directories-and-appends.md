Fixed

- The trust-anchor guard judges a relative write in every directory the command names for it: a `cd` or `pushd` target, and the directory option of `env` (`-C`) and `sudo` (`-D`)
- The trust-anchor guard refuses a write through a variable whose first assignment in the command is `+=`; the refusal names the form that passes (assign with `=` first)
- `tm hook --pm-guard` and `tm hook --egress-guard` bound the work they spend on one call and refuse a command that needs more, under GP-004, in every session
- `tm hook --pm-guard` refuses a command, under GP-004 and in every session, when its 8 s deadline passes while it reads the text of the command; the refusal says to run the command again or split it. A deadline that passes in a disk, daemon or process read keeps its answer
