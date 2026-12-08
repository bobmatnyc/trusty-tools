Security

- `ta approve <instance> <key> --yes` now sends the approval proof to the
  Architect as the new optional `proof` argument of `architect_send`, a string
  of compact JSON of at most 1024 bytes
  ([#13006](https://github.com/bobmatnyc/trusty-tools/issues/13006)). `text`,
  `sender` and `kind` are unchanged. The proof is sealed again, with a new
  nonce, for each send attempt. The `decided` line in `approvals.jsonl` keeps
  a copy for audit only.
- Proof format v2: the seal now covers the exact text sent (for the Architect,
  the whole message, envelope included), the target as `aud` (`architect`,
  `tm` or `tc`), and the call's `sender`, `kind` and `urgent`. A proof sealed
  for one target or one text fails at any other. A proof expires 2 minutes
  after it is issued (was 10). A v1 proof is rejected.
- `ta approve` refuses, before the presence prompt where it can, and sends
  nothing when: the proposal key is not 1 to 128 bytes of printable ASCII
  without space; the Architect message does not name the key on its first
  `key: ` line before `request:`; or the message would be refused by the
  Architect. A proof longer than 1024 bytes is refused, not cut.
