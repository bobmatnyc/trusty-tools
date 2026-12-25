Changed

- `tm savings record read` takes `--input-per-million` as optional. Without it the row is priced from the model the session runs, from the sources and the per-version price table the divert and compress rows use, and `model_source` names where that model came from. A model with no known price (including Haiku 5.5, which is priced by prompt size) or an unreadable model record writes no row and exits non-zero. `--model-source` without a price is refused (refs [#13629](https://github.com/bobmatnyc/trusty-tools/issues/13629))
