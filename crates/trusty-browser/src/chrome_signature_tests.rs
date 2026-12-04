//! Unit tests for `chrome_signature.rs`: the parent-signature verdict on an
//! injected probe, the code-directory parser, and (macOS) a live process whose
//! app bundle is replaced on disk while it runs (#12436).

use sha2::{Digest, Sha256};

use super::*;

const OLD_PLIST: &[u8] = b"<plist>158.0.8127.91</plist>";
const NEW_PLIST: &[u8] = b"<plist>158.0.8127.108</plist>";
const PENDING: &str = "host_chrome_update_pending";

/// An injected probe: fixed codesign, kernel and disk answers.
struct Fake {
    signed: Result<bool, io::ErrorKind>,
    kernel: Option<KernelSignature>,
    disk: Option<&'static [u8]>,
}

impl SignatureProbe for Fake {
    fn codesign(&self, _pid: i32, _requirement: &str) -> io::Result<bool> {
        self.signed.map_err(io::Error::from)
    }

    fn kernel(&self, _pid: i32) -> io::Result<KernelSignature> {
        self.kernel
            .clone()
            .ok_or_else(|| io::Error::from(io::ErrorKind::PermissionDenied))
    }

    fn disk_info_plist(&self) -> io::Result<Vec<u8>> {
        self.disk
            .map(<[u8]>::to_vec)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }
}

/// The kernel's record of a running Chrome signed with `plist`.
fn chrome(plist: &[u8]) -> KernelSignature {
    KernelSignature {
        identifier: Some("com.google.Chrome".into()),
        team: Some("EQHXZ8M8AV".into()),
        info_plist_hash: Some(Sha256::digest(plist).to_vec()),
    }
}

/// Chrome running 158.0.8127.91 with 158.0.8127.108 on disk: codesign fails as it does live.
fn updated_on_disk(kernel: KernelSignature) -> Fake {
    Fake {
        signed: Ok(false),
        kernel: Some(kernel),
        disk: Some(NEW_PLIST),
    }
}

fn code(r: Result<(), HostRefused>) -> &'static str {
    r.err().map_or("accepted", |e| e.code)
}

#[test]
fn a_chrome_like_record_under_a_waiting_update_is_refused_update_pending() {
    let probe = updated_on_disk(chrome(OLD_PLIST));
    let verdict = parent_signature(&probe, 42, &CHROME_PIN);
    // A failed codesign is never an accept, however much the kernel record looks like Chrome.
    let Err(refused) = verdict else {
        panic!("a codesign failure was accepted");
    };
    assert_eq!(refused.code, PENDING);
}

#[test]
fn a_bad_signature_is_refused_host_codesign() {
    // No update waiting: the on-disk Info.plist is the one the running code was signed with.
    let current = Fake {
        disk: Some(OLD_PLIST),
        ..updated_on_disk(chrome(OLD_PLIST))
    };
    assert_eq!(
        code(parent_signature(&current, 42, &CHROME_PIN)),
        "host_codesign"
    );
    // An Info.plist differs on disk, but the running code is not the pinned Chrome.
    let mut other_id = chrome(OLD_PLIST);
    other_id.identifier = Some("com.google.Chrome.canary".into());
    let mut other_team = chrome(OLD_PLIST);
    other_team.team = Some("ABCDE12345".into());
    let mut no_team = chrome(OLD_PLIST);
    no_team.team = None;
    let mut no_seal = chrome(OLD_PLIST);
    no_seal.info_plist_hash = None;
    for kernel in [other_id, other_team, no_team, no_seal] {
        let probe = updated_on_disk(kernel.clone());
        assert_eq!(
            code(parent_signature(&probe, 42, &CHROME_PIN)),
            "host_codesign",
            "{kernel:?}"
        );
    }
}

#[test]
fn a_read_error_falls_back_to_host_codesign() {
    let no_kernel = Fake {
        kernel: None,
        ..updated_on_disk(chrome(OLD_PLIST))
    };
    assert_eq!(
        code(parent_signature(&no_kernel, 42, &CHROME_PIN)),
        "host_codesign"
    );
    let no_disk = Fake {
        disk: None,
        ..updated_on_disk(chrome(OLD_PLIST))
    };
    assert_eq!(
        code(parent_signature(&no_disk, 42, &CHROME_PIN)),
        "host_codesign"
    );
}

#[test]
fn a_codesign_error_is_never_an_accept() {
    let failing = |signed| Fake {
        signed,
        ..updated_on_disk(chrome(OLD_PLIST))
    };
    let other = failing(Err(io::ErrorKind::Other));
    assert_eq!(
        code(parent_signature(&other, 42, &CHROME_PIN)),
        "host_not_native_host"
    );
    let slow = failing(Err(io::ErrorKind::TimedOut));
    assert_eq!(
        code(parent_signature(&slow, 42, &CHROME_PIN)),
        "host_timeout"
    );
    let signed = Fake {
        signed: Ok(true),
        kernel: None,
        disk: None,
    };
    assert_eq!(code(parent_signature(&signed, 42, &CHROME_PIN)), "accepted");
}

/// A one-directory superblob: special slots -2 and -1, no code slots.
fn blob(hash_type: u8, info: &[u8; 32]) -> (Vec<u8>, [u8; 20]) {
    let size = if hash_type == 3 { 20 } else { 32 };
    let hash_offset = 44 + 2 * size;
    let mut cd = Vec::new();
    for word in [0xfade_0c02_u32, hash_offset as u32, 0x20400, 0] {
        cd.extend(word.to_be_bytes());
    }
    for word in [hash_offset as u32, 44, 2, 0, 0] {
        cd.extend(word.to_be_bytes());
    }
    cd.extend([size as u8, hash_type, 0, 12, 0, 0, 0, 0]);
    cd.extend(vec![7u8; size]);
    cd.extend(&info[..size]);
    let mut cdhash = [0u8; 20];
    cdhash.copy_from_slice(&Sha256::digest(&cd)[..20]);
    let mut sb = Vec::new();
    for word in [0xfade_0cc0_u32, (20 + cd.len()) as u32, 1, 0, 20] {
        sb.extend(word.to_be_bytes());
    }
    sb.extend(cd);
    (sb, cdhash)
}

#[test]
fn info_plist_hash_reads_the_matching_code_directory() {
    let info: [u8; 32] = Sha256::digest(OLD_PLIST).into();
    let (sb, cdhash) = blob(2, &info);
    assert_eq!(info_plist_hash(&sb, &cdhash), Some(info.to_vec()));
    let (sb, cdhash) = blob(3, &info);
    assert_eq!(info_plist_hash(&sb, &cdhash), Some(info[..20].to_vec()));
}

#[test]
fn info_plist_hash_refuses_malformed_blobs() {
    let info: [u8; 32] = Sha256::digest(OLD_PLIST).into();
    let (sb, cdhash) = blob(2, &info);
    assert_eq!(info_plist_hash(&sb, &[0u8; 20]), None, "other cdhash");
    assert_eq!(info_plist_hash(&sb[..sb.len() - 1], &cdhash), None);
    let mut bad_magic = sb.clone();
    bad_magic[0] = 0;
    assert_eq!(info_plist_hash(&bad_magic, &cdhash), None);
    let (sha1, cdhash1) = blob(1, &info);
    assert_eq!(info_plist_hash(&sha1, &cdhash1), None, "SHA-1 directory");
    let (zero, cdhash0) = blob(2, &[0u8; 32]);
    assert_eq!(info_plist_hash(&zero, &cdhash0), None, "empty slot");
    assert_eq!(info_plist_hash(&[], &cdhash), None);
}

/// A real process whose app bundle is replaced on disk while it runs.
#[cfg(target_os = "macos")]
mod live {
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};

    use super::*;

    const ID: &str = "com.trusty.test12436";

    /// Kills the child on drop, so a failed assertion leaves no process behind.
    struct Running(Child);

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn plist(version: &str) -> String {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>CFBundleIdentifier</key><string>{ID}</string>\
             <key>CFBundleExecutable</key><string>T</string>\
             <key>CFBundleVersion</key><string>{version}</string>\
             </dict></plist>\n"
        )
    }

    /// `T.app`: a copy of `/bin/sleep` sealed with Info.plist `version`, ad-hoc signed.
    fn signed_app(dir: &Path, version: &str) -> PathBuf {
        let app = dir.join(version).join("T.app");
        std::fs::create_dir_all(app.join("Contents/MacOS")).expect("mkdir");
        std::fs::copy("/bin/sleep", app.join("Contents/MacOS/T")).expect("copy sleep");
        std::fs::write(app.join("Contents/Info.plist"), plist(version)).expect("plist");
        let status = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(&app)
            .stderr(Stdio::null())
            .status()
            .expect("codesign");
        assert!(status.success(), "codesign --sign - {}", app.display());
        app
    }

    fn run(app: &Path) -> (Running, i32) {
        let child = Command::new(app.join("Contents/MacOS/T"))
            .arg("60")
            .spawn()
            .expect("spawn");
        let pid = i32::try_from(child.id()).expect("pid");
        (Running(child), pid)
    }

    #[test]
    fn kernel_record_reads_the_info_plist_the_process_runs_with() {
        let dir = tempfile::tempdir().expect("tmp");
        let app = signed_app(dir.path(), "1.0");
        let (_run, pid) = run(&app);
        let record = kernel_signature(pid).expect("csops");
        assert_eq!(record.identifier.as_deref(), Some(ID));
        let sealed = record.info_plist_hash.expect("sealed Info.plist");
        let on_disk = Sha256::digest(plist("1.0").as_bytes());
        assert_eq!(sealed[..], on_disk[..sealed.len()]);
    }

    #[test]
    fn an_app_updated_on_disk_while_running_is_refused_update_pending() {
        let dir = tempfile::tempdir().expect("tmp");
        let app = signed_app(dir.path(), "1.0");
        let (_run, pid) = run(&app);
        let probe = SystemProbe {
            info_plist: app.join("Contents/Info.plist"),
        };
        let requirement = format!("identifier \"{ID}\"");
        let pin = SignerPin {
            requirement: &requirement,
            identifier: ID,
            team: None,
        };
        assert_eq!(code(parent_signature(&probe, pid, &pin)), "accepted");

        // The updater's swap: the bundle's Info.plist is replaced under the running code.
        let staged = app.join("Contents/Info.plist.new");
        std::fs::write(&staged, plist("2.0")).expect("stage");
        std::fs::rename(&staged, app.join("Contents/Info.plist")).expect("swap");
        assert_eq!(probe.codesign(pid, pin.requirement).ok(), Some(false));
        // The kernel still names the pinned code; the verdict is a refusal all the same.
        let record = probe.kernel(pid).expect("csops");
        assert_eq!(record.identifier.as_deref(), Some(ID));
        assert_eq!(code(parent_signature(&probe, pid, &pin)), PENDING);

        // A parent that is not the pinned code keeps today's refusal.
        let other = SignerPin {
            requirement: "identifier \"com.trusty.other12436\"",
            identifier: "com.trusty.other12436",
            team: None,
        };
        assert_eq!(code(parent_signature(&probe, pid, &other)), "host_codesign");
    }
}
