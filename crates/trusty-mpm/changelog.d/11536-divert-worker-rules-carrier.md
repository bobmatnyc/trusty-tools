Fixed
- Divert workers now carry `TRUSTY_MPM_DIVERT_WORKER` instead of `TRUSTY_MPM_DISABLE_HOOKS`. It lifts pm-guard enforcement and switches tm's other hooks off like before, but `tm hook --pm-guard` still appends the project-rules block to an `Agent`/`Task` dispatch. `TRUSTY_MPM_DISABLE_HOOKS` and `TRUSTY_MPM_PM_UNRESTRICTED` are unchanged and win when set beside it (#11536).
