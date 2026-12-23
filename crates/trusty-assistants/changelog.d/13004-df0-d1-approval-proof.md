Security

- `ta approve <instance> <key> --yes` now asks for Touch ID or the login
  password before it sends anything, and seals an approval proof
  ([#13004](https://github.com/bobmatnyc/trusty-tools/issues/13004)). It shows
  the request key and the request's first line with content, on stderr and in
  the dialog, then, only after a Granted result, seals a tier-0 proof (`sub`,
  `assistant`, `key`, `iat`, `exp`, `nonce`, `aud`, `tier`, `method` and the
  request body's SHA-256) with
  HMAC-SHA256 under the login Keychain item `trusty-assistants.architect-proxy`
  / `request-hmac-v1`, made on first use. The proof is written on the
  approval's `decided` line in `approvals.jsonl`.
- The shown line escapes control characters, Unicode bidirectional controls,
  zero-width characters and every other character that renders as nothing
  (Unicode Default_Ignorable_Code_Point, such as tag characters, variation
  selectors and Hangul fillers, plus U+FFF9 to U+FFFB), as `\u{1b}`, `\r` or
  `\u{e0041}`. A request cannot redraw the terminal or the dialog, or hide
  text behind characters the owner cannot see; a first line made only of
  such characters shows as its escapes. It shows at most 120 characters and ends
  `[NOT ALL SHOWN: ...]` with a count when the request has more characters or
  more lines. The proof still covers the full, unmodified request.
- The proof's `sub` is the account of the process's user id, read from the
  system account database; `USER` is not read. When the user id has no
  account, nothing is sent or recorded.
- Over SSH, off macOS, or on any presence result other than Granted, or when
  the key cannot be read, nothing is sent or recorded and the command exits
  non-zero naming the reason. `ta approve` without `--yes` is unchanged.
- A proof expires 10 minutes after it is issued, carries a 256-bit random
  nonce, and fails verification when any field or the request body changes,
  or when it is issued more than 30 seconds ahead of the checker's clock.
