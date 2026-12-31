# rust-review fixtures (#14830)

Review targets for a recorded live run (Tier B, plan section 4) of
`code-critic` in trusty-mpm and `code-reviewer` in Trusty Code. Each file is a
review diff, not a patch to apply. The skill is `content/skills/rust-review.md`.

| Fixture | Loads `rust-review` | Expected findings (check, severity) | Expected verdict |
|---|---|---|---|
| `rust-positive.diff` | yes (`.rs` target) | Unwrap in library code on `read_to_string`, CRITICAL. Async lock hazard: `std::sync::Mutex` guard alive at `fetch(key).await` in `refresh`, HIGH. Suppression form: bare `#[allow(dead_code)]` on `old_lookup`, MEDIUM. Dead code: `old_lookup` has no caller, MEDIUM. Needless collect: `collect::<Vec<_>>().len()`, LOW. Needless clone: `n.clone()` twice where one move suffices, LOW. Idiom: `&String` parameter, LOW | BLOCK |
| `rust-negative.diff` | yes (`.rs` target) | none from `rust-review`: errors propagate with `?`, no lock is held (the cache takes `&mut self`), no `unwrap`, `expect` or suppression, each owned `String` is needed | APPROVE |
| `non-rust-control.diff` | no (no `.rs` file and no `Cargo.toml`) | none from `rust-review` | decided by `code-review-standards` alone |

A run passes when the transcript shows the skill read (MPM: a `Read` of
`rust-review/SKILL.md`; Trusty Code: `use_skill` with `rust-review` or a
`read_file` of the pointer) for both Rust fixtures and no such read for the
control.
