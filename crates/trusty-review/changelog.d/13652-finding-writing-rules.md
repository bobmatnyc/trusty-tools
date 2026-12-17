Fixed

- The line-citation gate no longer withholds a finding for fix code it backticks after a clause-opening fix verb ("…; use `toHaveCount(n)`", "Add `lock: SHARED_ADMIN_LOCK`.", also "prefer", "switch to", "wrap in") or for the `new` span of "replace `old` with `new`" when "replace" opens its clause. A fix verb in mid-clause ("the handlers use `x`", "these lines replace `a` with `b`") cues nothing, so a span after it is still checked against the file (Refs #13652).
- A finding withheld after the verifier because it does not resolve at the head now names the fragment that failed in `missing_fragment` (Refs #13652).
- The `body` schema description and the repository-skills closing block say that backticks hold only code from the cited file: fix code goes in `suggested_replacement` or plain words, skill rule text and example code are never backticked, and each rule a finding reports is its own finding (Refs #13652).
