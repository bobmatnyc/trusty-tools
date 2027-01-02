Changed

- The public error enums `AdminRefusal`, `BindingError`, `UnknownReason` and `ScopeDenied` are now `#[non_exhaustive]`, so a later variant is not a semver break. A crate outside trusty-memory that matches one of them needs a `_` arm (Refs #14699, #9273).
