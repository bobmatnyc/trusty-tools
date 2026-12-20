//! Refuse a prebuilt Linux binary whose glibc need exceeds the host's (#13712).
//!
//! Why: some Linux gnu assets (trusty-memory, trusty-summarizer) are built on
//! ubuntu-24.04 and need `GLIBC_2.38`/`GLIBC_2.39`. Placed on an older host
//! they cannot start, and the install only learns that at the health gate.
//! What: [`required_glibc`] reads the highest `GLIBC_x.y` version need from the
//! binary's bytes; [`check_binary`] compares it to the host glibc and returns
//! [`GlibcTooOld`] when the binary needs more. This is a precheck, not a
//! security gate: when either version cannot be determined it does not block.
//! Test: `tests` in this file.

use std::path::Path;

/// A prebuilt binary needs a newer glibc than the host has.
///
/// Why: the message is what the user reads, so it names the crate, both
/// versions and the source-build stopgap.
/// What: carried into the prebuilt fallback reason by `install_from_urls`.
/// Test: `tests::refuses_when_need_exceeds_host`.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error(
    "{crate_name}: prebuilt {binary} needs glibc {}.{}, but this host has glibc {}.{}; \
     refusing to install it. Build from source instead: cargo install {crate_name} --locked",
    required.0, required.1, host.0, host.1
)]
pub struct GlibcTooOld {
    /// Crate being installed.
    pub crate_name: String,
    /// File name of the offending binary.
    pub binary: String,
    /// Highest `GLIBC_x.y` the binary needs.
    pub required: (u32, u32),
    /// The host glibc.
    pub host: (u32, u32),
}

/// Highest `GLIBC_x.y` version need in an ELF image, or `None`.
///
/// Why: the binary itself is the only reliable record of its glibc floor; no
/// per-crate table can drift from it.
/// What: returns `None` unless `bytes` starts with the ELF magic (a Mach-O or
/// script is not judged). Otherwise scans for NUL-terminated `GLIBC_<maj>.<min>`
/// strings (the version-need names in `.dynstr`; an optional `.patch` is
/// ignored) and returns the largest. `None` when there are none (e.g. musl or
/// static binaries).
/// Test: `tests::reads_highest_need`, `tests::non_elf_is_undetermined`,
/// `tests::elf_without_glibc_need_is_undetermined`.
pub fn required_glibc(bytes: &[u8]) -> Option<(u32, u32)> {
    const TAG: &[u8] = b"GLIBC_";
    if !bytes.starts_with(b"\x7fELF") {
        return None;
    }
    let mut best: Option<(u32, u32)> = None;
    let mut i = 0;
    while let Some(off) = find(&bytes[i..], TAG) {
        let start = i + off + TAG.len();
        i = start;
        let end = bytes[start..]
            .iter()
            .position(|&b| b == 0)
            .map_or(bytes.len(), |p| start + p);
        let Ok(text) = std::str::from_utf8(&bytes[start..end]) else {
            continue;
        };
        if let Some(v) = parse_version(text) {
            best = best.max(Some(v));
        }
    }
    best
}

/// Parse `maj.min` or `maj.min.patch` (digits only) into `(maj, min)`.
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let mut parts = text.split('.');
    let major = parts.next()?;
    let minor = parts.next()?;
    let patch_ok = parts.all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !(digits(major) && digits(minor) && patch_ok) {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// First index of `needle` in `hay`.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Refuse `binary` when its glibc need exceeds `host`.
///
/// Why: stops a binary that cannot start from reaching the install dir and the
/// health gate.
/// What: `Ok(())` when `host` is `None` (macOS, musl, `ldd` missing), when the
/// file cannot be read, or when [`required_glibc`] is `None` — each is
/// undeterminable, and this precheck does not block on it. Otherwise
/// `Err(GlibcTooOld)` iff required > host.
/// Test: `tests::refuses_when_need_exceeds_host`, `tests::passes_when_need_within_host`,
/// `tests::undeterminable_does_not_block`.
pub fn check_binary(
    crate_name: &str,
    binary: &Path,
    host: Option<(u32, u32)>,
) -> Result<(), GlibcTooOld> {
    let Some(host) = host else { return Ok(()) };
    let Ok(bytes) = std::fs::read(binary) else {
        return Ok(());
    };
    match required_glibc(&bytes) {
        Some(required) if required > host => Err(GlibcTooOld {
            crate_name: crate_name.to_owned(),
            binary: binary
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
            required,
            host,
        }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake ELF image carrying the given version-need strings.
    fn elf(needs: &[&str]) -> Vec<u8> {
        let mut b = b"\x7fELF\x02\x01\x01\0".to_vec();
        for n in needs {
            b.extend_from_slice(n.as_bytes());
            b.push(0);
        }
        b
    }

    fn write(dir: &Path, bytes: &[u8]) -> std::path::PathBuf {
        let p = dir.join("trusty-memory");
        std::fs::write(&p, bytes).expect("write fixture");
        p
    }

    #[test]
    fn reads_highest_need() {
        let b = elf(&[
            "GLIBC_2.2.5",
            "GLIBC_2.39",
            "GLIBC_2.9",
            "GLIBC_PRIVATE",
            "GLIBC_2.38",
        ]);
        assert_eq!(required_glibc(&b), Some((2, 39)));
        assert_eq!(parse_version("2.17"), Some((2, 17)));
        assert_eq!(parse_version("2.x"), None);
        assert!((2, 39) > (2, 36) && (2, 9) < (2, 17));
    }

    #[test]
    fn non_elf_is_undetermined() {
        assert_eq!(required_glibc(b"\xcf\xfa\xed\xfeGLIBC_2.39\0"), None);
    }

    #[test]
    fn elf_without_glibc_need_is_undetermined() {
        assert_eq!(required_glibc(&elf(&["libc.musl-x86_64.so.1"])), None);
    }

    #[test]
    fn refuses_when_need_exceeds_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = write(dir.path(), &elf(&["GLIBC_2.39"]));
        let err = check_binary("trusty-memory", &p, Some((2, 36))).expect_err("must refuse");
        assert_eq!((err.required, err.host), ((2, 39), (2, 36)));
        let msg = err.to_string();
        for want in [
            "trusty-memory",
            "2.39",
            "2.36",
            "cargo install trusty-memory --locked",
        ] {
            assert!(msg.contains(want), "{msg} lacks {want}");
        }
    }

    #[test]
    fn passes_when_need_within_host() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = write(dir.path(), &elf(&["GLIBC_2.17", "GLIBC_2.36"]));
        assert_eq!(check_binary("trusty-memory", &p, Some((2, 36))), Ok(()));
    }

    #[test]
    fn undeterminable_does_not_block() {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = write(dir.path(), &elf(&["GLIBC_2.39"]));
        // Host unknown (macOS, musl): no block.
        assert_eq!(check_binary("trusty-memory", &p, None), Ok(()));
        // Unreadable binary: no block.
        let missing = dir.path().join("absent");
        assert_eq!(
            check_binary("trusty-memory", &missing, Some((2, 17))),
            Ok(())
        );
        // No GLIBC need in the image: no block.
        let q = write(dir.path(), b"#!/bin/sh\n");
        assert_eq!(check_binary("trusty-memory", &q, Some((2, 17))), Ok(()));
    }
}
