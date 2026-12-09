//! The parent Chrome's code-signature proof, as the enrollment check runs it.
//!
//! Why: after Chrome's updater replaces the app bundle on disk, a Chrome that
//! keeps running fails `codesign -v -R=<requirement> <pid>` with "invalid
//! Info.plist": codesign's dynamic check also re-reads the bundle on disk,
//! whose Info.plist no longer matches the running code (#12436).
//! What: [`parent_signature`] runs codesign; a failure is always a refusal.
//! The kernel's record of the running code (`csops`) and the bundle's
//! Info.plist only choose its code: [`UPDATE_PENDING`] ("relaunch Chrome")
//! when an update waits on disk, else `host_codesign`. The OS reads sit behind
//! [`SignatureProbe`] so tests can reproduce the updated-on-disk state.
//! Test: `chrome_signature_tests.rs`.

use std::io;
use std::path::PathBuf;

use crate::peer_darwin::{CHROME_EXE, CHROME_REQUIREMENT, HostRefused};

/// The bundle Info.plist of [`CHROME_EXE`].
pub const CHROME_INFO_PLIST: &str = "/Applications/Google Chrome.app/Contents/Info.plist";

/// What the parent must be: the requirement codesign checks, and the identity
/// the kernel records for the running code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignerPin<'a> {
    /// Designated requirement for `codesign -v -R`.
    pub requirement: &'a str,
    /// `identifier "<id>"`, the code directory's signing identifier.
    pub identifier: &'a str,
    /// `certificate leaf[subject.OU]`, the team ID; `None` only for unsigned-team test code.
    pub team: Option<&'a str>,
}

/// Chrome Stable, as [`CHROME_REQUIREMENT`] names it.
pub const CHROME_PIN: SignerPin<'static> = SignerPin {
    requirement: CHROME_REQUIREMENT,
    identifier: "com.google.Chrome",
    team: Some("EQHXZ8M8AV"),
};

/// The kernel's code-signing record of a running process (`csops`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KernelSignature {
    /// `CS_OPS_IDENTITY`, the signing identifier.
    pub identifier: Option<String>,
    /// `CS_OPS_TEAMID`.
    pub team: Option<String>,
    /// The Info.plist hash sealed in the running code directory (SHA-256, at the
    /// directory's hash size); `None` when there is none or it cannot be read.
    pub info_plist_hash: Option<Vec<u8>>,
}

/// The OS reads behind [`parent_signature`]; [`SystemProbe`] is the real one.
pub trait SignatureProbe {
    /// `codesign -v -R=<requirement> <pid>`; `Ok(true)` when it passes.
    fn codesign(&self, pid: i32, requirement: &str) -> io::Result<bool>;
    /// The kernel's record of `pid`'s running code.
    fn kernel(&self, pid: i32) -> io::Result<KernelSignature>;
    /// The bytes of the on-disk bundle Info.plist.
    fn disk_info_plist(&self) -> io::Result<Vec<u8>>;
}

/// The real probe: `/usr/bin/codesign`, `csops`, and the Info.plist at `info_plist`.
#[derive(Debug, Clone)]
pub struct SystemProbe {
    /// The on-disk bundle Info.plist to compare with the running code.
    pub info_plist: PathBuf,
}

impl SystemProbe {
    /// The probe for Chrome Stable in `/Applications` ([`CHROME_EXE`]'s bundle).
    pub fn chrome() -> SystemProbe {
        debug_assert!(CHROME_EXE.starts_with("/Applications/Google Chrome.app/Contents/"));
        SystemProbe {
            info_plist: PathBuf::from(CHROME_INFO_PLIST),
        }
    }
}

impl SignatureProbe for SystemProbe {
    fn codesign(&self, pid: i32, requirement: &str) -> io::Result<bool> {
        crate::peer_darwin::codesign_pid(pid, requirement)
    }

    fn kernel(&self, pid: i32) -> io::Result<KernelSignature> {
        kernel_signature(pid)
    }

    fn disk_info_plist(&self) -> io::Result<Vec<u8>> {
        std::fs::read(&self.info_plist)
    }
}

/// The refusal code when Chrome must relaunch into an update waiting on disk.
pub const UPDATE_PENDING: &str = "host_chrome_update_pending";
/// Its text; the popup shows the same sentence, then the code.
pub const UPDATE_PENDING_TEXT: &str = "Chrome has an update waiting. Relaunch Chrome, then Connect";

/// True when the running code is the pinned one and the Info.plist sealed in
/// it is not the one on disk. Any read error is `false`.
fn update_waiting(probe: &impl SignatureProbe, pid: i32, pin: &SignerPin<'_>) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(kernel) = probe.kernel(pid) else {
        return false;
    };
    if kernel.identifier.as_deref() != Some(pin.identifier) || kernel.team.as_deref() != pin.team {
        return false;
    }
    let Some(sealed) = kernel.info_plist_hash.as_deref() else {
        return false;
    };
    let Ok(disk) = probe.disk_info_plist() else {
        return false;
    };
    Sha256::digest(&disk).get(..sealed.len()) != Some(sealed)
}

/// The parent's code-signature verdict.
///
/// Why: the enrollment check's identity proof is Chrome's code signature
/// against [`CHROME_REQUIREMENT`]. codesign also re-reads the bundle on disk,
/// so a Chrome running under a waiting update fails it, and the owner saw a
/// bare `host_codesign` with no hint to relaunch (#12436).
/// What: codesign passes, `Ok(())`; over 5 s, `host_timeout`; any other
/// codesign error, `host_not_native_host`. codesign fails: always a refusal.
/// Its code is [`UPDATE_PENDING`] when the kernel's record names the pinned
/// identifier and team and seals an Info.plist that differs from the one on
/// disk; otherwise, including any read error, `host_codesign`.
/// Test: `a_chrome_like_record_under_a_waiting_update_is_refused_update_pending`,
/// `a_bad_signature_is_refused_host_codesign`,
/// `a_read_error_falls_back_to_host_codesign`,
/// `a_codesign_error_is_never_an_accept`,
/// `an_app_updated_on_disk_while_running_is_refused_update_pending`.
pub fn parent_signature(
    probe: &impl SignatureProbe,
    pid: i32,
    pin: &SignerPin<'_>,
) -> Result<(), HostRefused> {
    match probe.codesign(pid, pin.requirement) {
        Ok(true) => Ok(()),
        // #12436: the kernel record only picks the refusal code; a failed codesign never accepts.
        Ok(false) if update_waiting(probe, pid, pin) => {
            Err(HostRefused::new(UPDATE_PENDING, UPDATE_PENDING_TEXT))
        }
        Ok(false) => Err(HostRefused::new(
            "host_codesign",
            "Chrome code identity could not be verified",
        )),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            Err(HostRefused::new("host_timeout", "codesign timed out"))
        }
        Err(e) => Err(HostRefused::new("host_not_native_host", e.to_string())),
    }
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    let w: [u8; 4] = b.get(at..at.checked_add(4)?)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(w)).ok()
}

/// The Info.plist hash sealed in the code directory of `blob` whose cdhash is `cdhash`.
///
/// Why: the kernel holds the running code's signature (`CS_OPS_BLOB`); its
/// Info.plist slot says which Info.plist the running Chrome was signed with,
/// so a different one on disk means the bundle was replaced under it.
/// What: walks the embedded-signature superblob (`0xfade0cc0`) for a code
/// directory (`0xfade0c02`, slot 0 or an alternate `0x1000..=0x1004`) hashed
/// with SHA-256 (type 2, 32 bytes; or type 3, 20 bytes) whose truncated
/// SHA-256 equals `cdhash`, and returns its special slot -1. An all-zero slot,
/// a malformed blob or no matching directory is `None`.
/// Test: `info_plist_hash_reads_the_matching_code_directory`,
/// `info_plist_hash_refuses_malformed_blobs`.
pub fn info_plist_hash(blob: &[u8], cdhash: &[u8; 20]) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};
    if be32(blob, 0)? != 0xfade_0cc0 {
        return None;
    }
    let count = be32(blob, 8)?;
    for i in 0..count.min(64) {
        let entry = 12 + 8 * i;
        let (kind, offset) = (be32(blob, entry)?, be32(blob, entry + 4)?);
        if kind != 0 && !(0x1000..=0x1004).contains(&kind) {
            continue;
        }
        if be32(blob, offset)? != 0xfade_0c02 {
            continue;
        }
        let cd = blob.get(offset..offset.checked_add(be32(blob, offset + 4)?)?)?;
        let size = usize::from(*cd.get(36)?);
        let kind_ok = matches!((cd.get(37), size), (Some(2), 32) | (Some(3), 20));
        if !kind_ok || Sha256::digest(cd)[..20] != cdhash[..] {
            continue;
        }
        let (hash_offset, special) = (be32(cd, 16)?, be32(cd, 24)?);
        if special < 1 {
            return None;
        }
        let slot = cd.get(hash_offset.checked_sub(size)?..hash_offset)?;
        return slot.iter().any(|b| *b != 0).then(|| slot.to_vec());
    }
    None
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn csops(
        pid: libc::pid_t,
        ops: libc::c_uint,
        useraddr: *mut libc::c_void,
        usersize: libc::size_t,
    ) -> libc::c_int;
}

/// `csops(pid, op)` into `buf`; `Ok(())` on a zero return.
#[cfg(target_os = "macos")]
fn cs_op(pid: i32, op: u32, buf: &mut [u8]) -> io::Result<()> {
    // SAFETY: `buf` is `buf.len()` writable bytes; csops writes at most that many.
    let rc = unsafe { csops(pid, op, buf.as_mut_ptr().cast(), buf.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A `csops` string answer (identity, team ID): an 8-byte header, then a NUL-terminated string.
#[cfg(target_os = "macos")]
fn cs_string(pid: i32, op: u32) -> Option<String> {
    let mut buf = [0u8; 1032];
    cs_op(pid, op, &mut buf).ok()?;
    let body = buf.get(8..)?;
    let end = body.iter().position(|b| *b == 0)?;
    String::from_utf8(body.get(..end)?.to_vec())
        .ok()
        .filter(|s| !s.is_empty())
}

/// The kernel's record of `pid`'s running code (`CS_OPS_CDHASH`, `IDENTITY`,
/// `TEAMID`, `BLOB`); an error when the kernel has no record of `pid`.
///
/// Test: `kernel_record_reads_the_info_plist_the_process_runs_with`.
#[cfg(target_os = "macos")]
pub fn kernel_signature(pid: i32) -> io::Result<KernelSignature> {
    let mut cdhash = [0u8; 20];
    cs_op(pid, 5, &mut cdhash)?;
    Ok(KernelSignature {
        identifier: cs_string(pid, 11),
        team: cs_string(pid, 14),
        info_plist_hash: kernel_blob(pid).and_then(|b| info_plist_hash(&b, &cdhash)),
    })
}

/// `CS_OPS_BLOB`: the size query (ERANGE, length in the header), then the blob.
#[cfg(target_os = "macos")]
fn kernel_blob(pid: i32) -> Option<Vec<u8>> {
    let mut head = [0u8; 8];
    if cs_op(pid, 10, &mut head).is_ok() {
        return None;
    }
    let len = be32(&head, 4)?;
    if !(12..=16 * 1024 * 1024).contains(&len) {
        return None;
    }
    let mut blob = vec![0u8; len];
    cs_op(pid, 10, &mut blob).ok()?;
    Some(blob)
}

/// Off macOS there is no kernel code-signing record.
#[cfg(not(target_os = "macos"))]
pub fn kernel_signature(_pid: i32) -> io::Result<KernelSignature> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "code-signing records require macOS",
    ))
}

#[cfg(test)]
#[path = "chrome_signature_tests.rs"]
mod tests;
