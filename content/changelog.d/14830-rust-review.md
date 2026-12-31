Added

- New `rust-review` skill: one table of Rust review checks (idiom, needless clone, allocation and collect, dead code, unused dependency, async lock hazard, suppression form, unwrap in library code) with how to detect each, its clippy or rustc lint, and a severity. `code-critic` and `code-analyzer` read it when the target or diff has `.rs` or a Rust crate `Cargo.toml`; Trusty Code's `code-reviewer` loads it with `use_skill` under the same rule (#14830).
