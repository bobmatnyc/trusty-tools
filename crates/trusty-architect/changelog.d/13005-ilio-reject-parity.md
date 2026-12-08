Fixed
- `trusty-architect-il ilio check` and `ilio apply` print every grammar reject followed by the planning lines, as `ilio.py` `check_all` does at the Architect freeze `2b2096bf06` (#13005); a field that repeats is labelled `pct[2]`.
- The dry run of the apply path (datg field caps, a command outside a copy block in an owner item, the state size bar) refuses through `IL-REJECT <code> <field>: <detail>` with exit 1, not `ilio: <msg>` with exit 2; a datg length refusal is `LONG <field>: <got> > <cap>`.
- `ilio check` and `ilio apply` append one `reject` row per reject line to `$ILIO_DIR/metrics.jsonl`.
- The IL Stop hook blocks on the first `check_all` line, so a planning or dry-run problem rejects the turn as the Python hook does.
- `datg add` and a `new:` D or A line refuse an option label holding `;` and a single option, with the freeze's `opts:` messages.
- The ledger session record cap is 8192 bytes, the freeze value (D9v), up from 2048; the IL dry run and the Stop hook no longer refuse a session record of 2049-8192 bytes.
