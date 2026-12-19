Added

- `trusty-architect-il-jobs runtime-selftest`: the Rust port of the Architect's `runtime_selftest.py`, with the same ten checks, output, exit code and `selftest-state.json`. The canary runs only with `--canary-root DIR`, and the poller check follows the cutover marker. No poller step starts it yet (Refs [#12087](https://github.com/bobmatnyc/trusty-tools/issues/12087))
