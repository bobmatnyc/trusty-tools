Fixed

- `tm secrets set` no longer reports a stopped mirrored set as `(stored)` with exit 0: it prints `(stopped) secret set KEY: nothing written` and exits non-zero, and `tm secrets import` counts such a key as failed (#14103).
