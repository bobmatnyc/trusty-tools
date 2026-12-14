Fixed
- `tm manager digest` now gives the model 4096 tokens instead of 900, so a local thinking model can finish reasoning and still write the narrative. When the model returns no narrative, the daemon logs a warning with the `finish_reason`, then returns the deterministic fallback as before ([#13490](https://github.com/bobmatnyc/trusty-tools/issues/13490))
