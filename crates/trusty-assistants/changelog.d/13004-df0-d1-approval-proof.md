Security

- `ta approve <instance> <key> --yes` now asks for Touch ID or the login
  password before it sends anything, and seals an approval proof
  ([#13004](https://github.com/bobmatnyc/trusty-tools/issues/13004)). It shows
  the request key and the first line of the request, then, only after a
  Granted result, seals a tier-0 proof (`sub`, `assistant`, `key`, `iat`,
  `exp`, `nonce`, `aud`, `tier`, `method` and the request body's SHA-256) with
  HMAC-SHA256 under the login Keychain item `trusty-assistants.architect-proxy`
  / `request-hmac-v1`, made on first use. The proof is written on the
  approval's `decided` line in `approvals.jsonl`.
- Over SSH, off macOS, or on any presence result other than Granted, or when
  the key cannot be read, nothing is sent or recorded and the command exits
  non-zero naming the reason. `ta approve` without `--yes` is unchanged.
- A proof expires 10 minutes after it is issued, carries a 256-bit random
  nonce, and fails verification when any field or the request body changes,
  or when it is issued more than 30 seconds ahead of the checker's clock.
