//! The TLS backend of the shipped binaries (#12262). Release builds both
//! `trusty-summarizer` and `trusty-summarizer-convert` from this workspace, so
//! this workspace's `Cargo.lock` is the dependency graph of both. No build, no
//! network: it reads the lock file as text.

use std::path::Path;

/// Packages that mean the binary links the system OpenSSL.
const FORBIDDEN: &[&str] = &["openssl-sys", "native-tls"];

/// Names of every `[[package]]` entry in a `Cargo.lock`.
fn locked_package_names(lock: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut in_package = false;
    for line in lock.lines() {
        let line = line.trim();
        if line == "[[package]]" {
            in_package = true;
        } else if in_package && let Some(rest) = line.strip_prefix("name = ") {
            names.push(rest.trim_matches('"'));
            in_package = false;
        }
    }
    names
}

/// Why (#12262): the 0.2.0 linux-gnu release linked `libssl.so.3` through
/// native-tls and failed to start on a host without that soname.
/// What: reads this workspace's `Cargo.lock` and fails if it resolves
/// `openssl-sys` or `native-tls`; it first checks that both shipped packages
/// parsed, so an unreadable lock cannot pass.
/// Test: This is the test.
#[test]
fn shipped_lock_resolves_no_openssl() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock");
    let lock = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let names = locked_package_names(&lock);
    for shipped in ["trusty-summarizer", "trusty-summarizer-convert"] {
        assert!(
            names.contains(&shipped),
            "{shipped} not found in {}",
            path.display()
        );
    }
    let found: Vec<&str> = names
        .iter()
        .copied()
        .filter(|n| FORBIDDEN.contains(n))
        .collect();
    assert!(
        found.is_empty(),
        "{} resolves {found:?}: a dependency asks for native-tls/OpenSSL; use its rustls feature (#12262)",
        path.display()
    );
}
