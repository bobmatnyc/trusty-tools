Added

- A Kani proof harness, `verdict_proofs::validate_ok_iff_spec`, built only under `cfg(kani)`, checks that `DgVerdict::validate` accepts exactly the records the §4.5 rules allow and rejects every other record with the reason those rules predict; `scripts/kani_prove.sh` runs it on demand on the Linux build host at a pinned Kani version, and `--faulty=revise|swap|all` checks that a removed rule and a swapped reason string each fail the proof at exactly the expected assertion. The normal build is unchanged. ([#13954](https://github.com/bobmatnyc/trusty-tools/issues/13954))
