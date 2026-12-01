Fixed
- `tm launch` (including `--detach`) now prints the project palace warnings on stderr, as `tm sessions start` does: a `TRUSTY_MEMORY_PALACE` naming another palace, a malformed palace pin, and an unreachable trusty-memory. It shows only the palace step's warnings, not other launch log lines; `RUST_LOG` still overrides (#11823).
