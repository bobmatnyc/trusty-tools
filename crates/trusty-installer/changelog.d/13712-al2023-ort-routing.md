Breaking

- **Version bumped 0.18.1 → 0.19.0 in this PR.** The public const `download::glibc::ORT_CRATES` grows from `[&str; 1]` to `[&str; 3]` (adds `trusty-memory` and `trusty-summarizer`). Array length is part of the type, so any downstream binding it as `[&str; 1]` stops compiling; under Cargo's 0.x rules a break takes the MINOR position, as in 0.6.0 (#13712).
