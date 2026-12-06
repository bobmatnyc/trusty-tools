Fixed
- `secrets.migrate` now lets a Keychain read and its write-lock wait run until the migrate deadline (300 s) instead of giving up at the 20 s per-call cut-off, so a person who takes longer than 20 s to answer the Keychain prompt still has the approval saved. Other Keychain calls keep the 20 s cut-off (#12479).
