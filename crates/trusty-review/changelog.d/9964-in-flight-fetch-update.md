Changed

- The in-flight review counter no longer calls `AtomicU64::fetch_update`, which Rust 1.99 deprecates; its behaviour is unchanged ([#9964](https://github.com/bobmatnyc/trusty-tools/issues/9964))
