Added

- New `tm-guards` skill: a PM reports a refusal it believes is a false positive verbatim to the Architect; the Architect diagnoses it, picks the narrowest `[pm_guard.rules]` key (today `secrets`, with what it lifts and what stays on) or files an issue for a new one, records it, applies it in the operator config, verifies with `tm doctor` and a hook probe, and switches it back on. Also the other guard switches and the known gaps ([#13268](https://github.com/bobmatnyc/trusty-tools/issues/13268))
