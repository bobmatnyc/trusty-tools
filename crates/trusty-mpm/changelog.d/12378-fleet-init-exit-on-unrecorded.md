Fixed
- `tm fleet init` now exits 1 when no `claude` appears after the Architect launch and the launch shim's record note cannot be read. It warned and exited 0, though the shim may have stopped an unrecorded `claude`. The error says the Architect was started but NOT bound and names the failed note read (#12378).
