# Build view goldens (#12284)

Synthetic inputs for the `build/` port of the Architect's `build_pipeline.py`,
`build_waits.py`, `build_context.py` and `dashboard_cancel.py`. No real repo,
owner or host data: repos are `org-a/alpha` and `org-b/beta`, URLs use
`example.invalid`.

- `pipeline/mk_input.py` writes `pipeline/*.input.json`.
- `gen.py` runs the frozen Python on every input and writes the
  `expected.json` files. The owner label and gate host name the script hard-codes
  are written as `Owner` and `GATE`; fixture paths are written as `<ROOT>`; audit times as `<TS>`.

Regenerate from this directory:

```sh
python3 -I pipeline/mk_input.py pipeline
python3 -I gen.py <architect checkout>/scripts
```

`build_context` runs against the real `dashboard_store.Store` on `context/store`
with `dashboard_il.discover` replaced by the metas in `context/cases.json`
(discover is outside the slice). `dashboard_cancel.handle` runs with its
request guard and body read replaced by the case body, and a fake
`cancel_run`. Tests: `tests/build_parity.rs`; text-rule unit values come
from the same Python (`src/build/tests.rs`).
