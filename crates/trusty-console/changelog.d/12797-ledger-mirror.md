Fixed
- The assistant handoff list parses the `cancel_intent`, `cancelled`, `notify_intent` and `notified` ledger records instead of counting them as skipped lines ([#12797](https://github.com/bobmatnyc/trusty-tools/issues/12797)). They change no served state.
