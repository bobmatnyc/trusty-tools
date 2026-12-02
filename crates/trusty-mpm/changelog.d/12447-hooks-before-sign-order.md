Changed

- `tm install` and `tm fleet init` move their closing verdicts into tested helpers, with no behaviour change (hooks and init failures are reported before a browser sign failure; [#12447](https://github.com/bobmatnyc/trusty-tools/issues/12447))
