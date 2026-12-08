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
- `ta approve` refuses an Architect proposal, before the presence prompt
  where it can, and sends nothing when: the proposal key is not 1 to 128
  bytes of printable ASCII without space; the Architect message does not name the key on its first
  `key: ` line before `request:`; or the message would be refused by the
  Architect. A proof longer than 1024 bytes is refused, not cut.
  tm and tc proposals keep every key `ta handoff` accepts.
- New `ta handoff verify`: the Architect runs it once per send that carries a
  proof. It reads one JSON object on stdin (verify-command contract 1), prints
  exactly one line, `ok` or `fail <reason>`, and exits 0 (verified), 1 (not
  verified) or 2 (bad input). It reads the approval key without a Keychain
  dialog and never creates it. Each proof is accepted once: its nonce is
  recorded, only after every other check passes, in the owner-only file
  `approval-proof-nonces.v1` in the trusty-agents data directory, shared by
  all assistant instances and kept for 150 seconds.
- `ta approve` now escapes the proposal key and task wherever it shows them
  on a terminal, the same way as the approval prompt: the review printed
  without `--yes` (task escaped line by line) and the `--yes` notice for a key
  already sent. Control, bidirectional and other invisible characters show
  as escapes such as `\u{1b}`. Error messages from `ta approve` and
  `ta handoff` are escaped the same way on the terminal. Their one-line JSON
  reports write those characters as JSON `\uXXXX` escapes, so the JSON
  decodes to the same values and ASCII-only output is unchanged. The stored,
  sealed and dispatched text is unchanged.
