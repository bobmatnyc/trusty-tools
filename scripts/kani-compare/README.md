# kani-compare: unit tests vs the Kani proof on identical mutants (#13954)

## Purpose

The #13954 pilot asks which unit tests of `DgVerdict::validate`
(`crates/trusty-delegation-guard/src/verdict.rs:237-273`) the Kani proof
`verdict_proofs::validate_ok_iff_spec` can replace. `run_compare.sh` runs the
same mutants through both sides on one host, one build setting and one
revision, and records what each side catches and what it costs.

The code under test is pinned at `a943b877b0c983d0f76d9874a4572996fd03cb5a`
(PR #13957). This directory adds files only; the runner refuses a tree whose
code differs from the pin.

## How to run

On the Linux build host only, from a clean checkout of branch
`kani/13954-compare` (pin plus this directory), with Kani at the version
`scripts/kani_prove.sh` pins:

```bash
KANI_COMPARE_OUT=<output dir> scripts/kani-compare/run_compare.sh
```

| Variable | Default | Meaning |
|---|---|---|
| `KANI_COMPARE_OUT` | new `mktemp -d` | output directory |
| `KANI_COMPARE_TOTAL_SECS` | 3600 | total budget for all steps |
| `KANI_COMPARE_STEP_SECS` | 1800 | cap for one step (as `kani_prove.sh`) |

`CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS` are used as set, so both sides share
one cache. Cargo runs with `CARGO_NET_OFFLINE=true`. The runner installs
nothing; it exits 2 when a tool (`/usr/bin/time`, `timeout`, `perl`, `cargo
kani`) is missing.

Order: `baseline build` (`cargo test --no-run`, warms the test build),
`baseline tests`, `baseline kani`, then per mutant `git apply`, `tests`,
`kani`, `git checkout -- .`. Each step runs under
`/usr/bin/time -v timeout --kill-after=30 <cap>`, where the cap is the smaller
of the step cap and the budget left. A capped step is recorded as `timeout`
and the run goes on; once the budget is spent, the remaining steps are
recorded as `timeout` with exit `-` and are not started.

Test command: `cargo test -p trusty-delegation-guard --no-fail-fast -- --exact <TESTS>`.
Kani command: `cargo kani -p trusty-delegation-guard --harness verdict_proofs::validate_ok_iff_spec --exact`,
the flags `kani_prove.sh` uses.

## Output

- `header.txt`: pin, HEAD, start and end time, `cargo --version`,
  `rustc --version`, `cargo kani --version`, `uname -a`, job and target-dir
  settings, caps, test, harness and mutant lists, total wall time.
- `results.tsv`: one row per step, columns
  `mutant side outcome wall_s user_s sys_s maxrss_kb exit`.
- `logs/<mutant>.<side>.log` and `logs/<mutant>.<side>.time` per step.

The host name (`uname -n`, long and short) is replaced by `<host>` in every
file.

`side` is `build`, `tests` or `kani`. `outcome`:

| Outcome | Meaning |
|---|---|
| `killed` | mutant: a test failed, or the proof reported `VERIFICATION:- FAILED` |
| `survived` | mutant: all 10 tests passed, or the proof verified |
| `pass` / `fail` | baseline: tests all pass; proof verifies with 9 of 9 covers |
| `compile-error` | `error[E…]`, `could not compile` or `Failed to compile` in the log |
| `timeout` | exit 124 or 137, or not started because the budget was spent |
| `error` | anything else, for example the harness was not selected |

CPU and RSS come from `time -v`, which counts every waited-for child
(cargo, rustc, kani-driver, CBMC). `maxrss_kb` is the largest single process,
not the sum. The first step of each side includes its cold compile when the
cache is cold; read the `baseline` rows to separate it.

## Tests

All ten `#[test]` functions of
`crates/trusty-delegation-guard/tests/verdict_schema.rs` (the runner checks the
list against the file at start):

| Test | What the proof covers | Note |
|---|---|---|
| `verdict_round_trips_through_json` | only the `validate` `Ok` path | keep: JSON round trip |
| `unknown_verdict_key_is_rejected` | nothing: fails in the parser | keep |
| `allow_with_failure_category_is_rejected` | all, with the exact reason | replacement candidate |
| `revise_without_rule_ref_is_rejected` | all, `Ok` and the exact reason | replacement candidate |
| `status_and_verdict_must_agree` | 4 of 5 cases; the 301-char case is outside the bound | partial |
| `mismatch_of_exactly_300_ascii_chars_is_ok` | nothing: `mismatch` is fixed at `"r1"` | keep |
| `mismatch_of_301_ascii_chars_is_rejected` | nothing | keep |
| `mismatch_of_300_two_byte_chars_is_ok` | nothing | keep |
| `mismatch_of_301_two_byte_chars_is_rejected` | nothing | keep |
| `verdict_citing_foreign_rule_is_rejected` | nothing: `validate_against` | keep |

"Replacement candidate" is by behaviour only. Kani runs on demand, not in CI,
so retiring a test removes CI coverage; that is a separate decision.

## Mutants

Each `mutants/<name>.patch` applies to the pin with `git apply`. Line numbers
are in `verdict.rs` at the pin. `revise` and `swap` are byte-identical to the
edits `kani_prove.sh --faulty=revise|swap` makes (same awk programs). The
predicted columns come from reading the source; `results.tsv` is the
evidence.

| Mutant | Line(s) | Change | Predicted tests | Predicted Kani |
|---|---|---|---|---|
| `revise` | 268-270 | delete the `Revise` without `rule_ref` arm | killed by `revise_without_rule_ref_is_rejected` | killed (Ok/Err and reason) |
| `swap` | 266, 269 | swap reasons "allow with failure_category" and "revise without rule_ref" | killed by the two replacement candidates | killed (reason only) |
| `len300_ge` | 238 | `>` to `>=` at the 300 check | killed by the two `..._300_..._is_ok` tests | survives: out of bound (negative control) |
| `no_receipt_guard` | 257-263 | delete the receipt guard | survives: no test has an empty receipt | killed |
| `receipt_no_account` | 258 | drop `&m.account` from the receipt check | survives | killed |
| `unavailable_fc_ignored` | 244 | unavailable record may carry `failure_category` | survives | killed |
| `swap_findings_disagree` | 246, 253 | swap reasons B and C | survives: the test checks `is_err` only | killed (reason) |
| `swap_disagree_receipt` | 253, 259 | swap reasons C and D | survives | killed (reason) |
| `chars_to_len` | 238 | `.chars().count()` to `.len()` | killed by `mismatch_of_300_two_byte_chars_is_ok` | survives: out of bound |
| `max_chars_301` | 15 | `MISMATCH_MAX_CHARS` 300 to 301 | killed by the two `..._301_..._is_rejected` tests | survives: out of bound, and the spec reads the same constant |

Reasons: A mismatch over 300 chars (238-239), B unavailable verdict carries
findings (244-246), C status, unavailable and verdict disagree (251-253),
D ok verdict without full receipt (257-262), E allow with failure_category
(265-266), F revise without rule_ref (268-269).

The receipt guard (`no_receipt_guard`, `receipt_no_account`) is predicted to
be caught by Kani only. The run confirms or refutes it.

Source of the mapping: `.claude/13954-ac2-mapping.md` (read of `cb4580604c68`)
and the audit points in the 2026-12-21 Kani pilot brief. At the pin the four
`mismatch_*` tests already exist, so the length-boundary gap the mapping
lists is closed by unit tests, not by the proof.
