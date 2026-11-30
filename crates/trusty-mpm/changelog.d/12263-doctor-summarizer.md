Added
- `tm doctor` has a `summarizer` row: `Ok` with the resolved path and the version `trusty-summarizer --version` prints, or `Warn` with the fix `tctl install trusty-summarizer` when the binary is not on PATH. The version probe is bounded at 2 s, so a wedged binary cannot hang the report (Refs [#12263](https://github.com/bobmatnyc/trusty-tools/issues/12263))
