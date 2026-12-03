Security
- `tm hook --pm-guard` now resolves a write destination spelled through a variable assigned earlier in the same command before it runs the protected-path and secret-name checks, so the write is judged as the literal path is. An ordinary variable destination is judged as before.
