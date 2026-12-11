Fixed
- `trusty-architect-session ctx-cycle`: gate 7 (`rate-limit`) now fails closed. An unreadable `ctx-cycle.jsonl` (any read error other than a missing file), or a live clear row for the session whose `ts` does not parse, fails the gate, so no `/clear` is typed; the re-gate before `/clear` applies the same rule. Before, both read as no clears and the gate passed (#12289).
