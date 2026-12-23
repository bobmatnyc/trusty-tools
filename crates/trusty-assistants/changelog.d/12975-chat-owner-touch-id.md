Security
- The ask daemon speaks protocol 5: a `chat` request with `owner_channel: true` at protocol 5 runs as the console's verified owner (`chat_owner`), with the owner's tools. The flag with any other origin or below protocol 5 changes nothing, and `chat_owner` in a request's own `origin` reads as `unknown`.
- A yes from the console's verified owner grants a pending write action only after a Touch ID or password answer at this Mac. The proof is bound to that one action, used once, and checked again under the store lock within its 120 s lifetime; a declined, timed out, unavailable or SSH prompt, a missing approval key, or a turn that ended during the prompt grants nothing and consumes nothing. A typed `ta ask` yes is unchanged.
- An owner chat yes in a thread file is refused until thread files record each turn's origin.
- The grant audit line names how it was granted: `via="touch_id"` or `via="typed"`.
- A write tool that `ta approve` runs for an approved action can no longer record a new pending action: a gated call there with no approval id is refused and nothing is stored.
- `propose_handoff` in a run of an approved action is refused and records no pending handoff proposal.
