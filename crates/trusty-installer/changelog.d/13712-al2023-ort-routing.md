Breaking

- The public const `download::glibc::ORT_CRATES` grows from `[&str; 1]` to `[&str; 3]` (adds `trusty-memory` and `trusty-summarizer`). Array length is part of the type, so any downstream binding it as `[&str; 1]` stops compiling (#13712).
