Security

- tokio moves to 1.53.4 for RUSTSEC-2026-0386 (I/O safety in `AsyncFd::new`). The Linux lifecycle `PinnedProcess` now registers its pidfd with `AsyncFd::register_with_interest`, which replaces the deprecated `AsyncFd::with_interest`; a registration failure still returns the same `register pidfd of <pid>` error and closes the pidfd (Refs [#13443](https://github.com/bobmatnyc/trusty-tools/issues/13443))
