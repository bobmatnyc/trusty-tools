//! The signatures of `rules.toml` and `approval.toml`, checked before anything in the file is used.
//!
//! Why: the file names its own signer, so reading that name first would let
//! unsigned text steer the check.
//! What: [`verify_policy`] reads the raw bytes, asks `ssh-keygen` which name
//! in the pinned signer list holds the signing key, and verifies the
//! signature over exactly those bytes. The signer list comes only from
//! `<signers_root>/<project>/allowed_signers`; a list inside the candidate's
//! repository or the policy folder is an error.
//! Test: this file's unit tests; every key in them is made in a temporary
//! directory and deleted with it.

use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use super::CheckRequest;
use super::error::{GateError, refuse, refuse_all, tool};
use super::host::{self, Ended};

/// The approval's file name inside the policy folder.
pub const APPROVAL_FILE: &str = "approval.toml";
/// The signature namespace of a ruleset and of an approval.
const NAMESPACE: &str = "trusty-rules";
/// An absolute path, so no `PATH` entry can stand in for it.
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
const TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT: u64 = 1024 * 1024;

/// Signed bytes whose signature is verified.
#[derive(Debug)]
pub struct Verified {
    pub bytes: Vec<u8>,
    /// The name the signer list gives the signing key.
    pub principal: String,
    /// `SHA256:...` of the signing key.
    pub fingerprint: String,
}

/// Read and verify the ruleset `request` names.
pub fn verify_policy(request: &CheckRequest, repo_top: &Path) -> Result<Verified, GateError> {
    let bytes = read(&request.policy.join("rules.toml"))?;
    verify_file(request, repo_top, "rules.toml", "ruleset", bytes)
}

/// Read and verify the approval beside the ruleset; `None` when there is none.
///
/// What: every refusal is check 8 and names the file. A link to nowhere is an
/// error, not an absent file.
/// Test: `an_approval_that_is_absent_unsigned_or_edited_is_refused`.
pub fn verify_approval(
    request: &CheckRequest,
    repo_top: &Path,
) -> Result<Option<Verified>, GateError> {
    let Some(bytes) = read_if_present(&request.policy.join(APPROVAL_FILE))? else {
        return Ok(None);
    };
    verify_file(request, repo_top, APPROVAL_FILE, "approval", bytes)
        .map(Some)
        .map_err(|e| match e {
            GateError::Refused(r) => {
                let named = r.findings.iter().map(|f| format!("{APPROVAL_FILE}: {f}"));
                refuse_all(8, named.collect())
            }
            other => other,
        })
}

/// The bytes of `path`, or `None` when no entry has that name.
pub fn read_if_present(path: &Path) -> Result<Option<Vec<u8>>, GateError> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        _ => read(path).map(Some),
    }
}

/// Refuse a host file that the candidate or the policy folder could bring.
pub fn keep_outside(what: &str, path: &Path, places: &[(&str, &Path)]) -> Result<(), GateError> {
    for (place, folder) in places {
        if real(path)?.starts_with(real(folder)?) {
            return Err(tool(format!("{what} {} is inside {place}", path.display())));
        }
    }
    Ok(())
}

fn verify_file(
    request: &CheckRequest,
    repo_top: &Path,
    file: &str,
    kind: &str,
    bytes: Vec<u8>,
) -> Result<Verified, GateError> {
    let policy = request.policy.as_path();
    let signers_path = request
        .signers_root
        .join(&request.project)
        .join("allowed_signers");
    let signers = read(&signers_path)?;
    let places = [("the repository", repo_top), ("the policy folder", policy)];
    keep_outside("signer list", &signers_path, &places)?;
    let signature = match host::read_regular(&policy.join(format!("{file}.sig"))) {
        Ok(signature) => signature,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(refuse(
                1,
                format!("{file}.sig is missing: the {kind} is unsigned"),
            ));
        }
        Err(e) => return Err(tool(format!("cannot read {file}.sig: {e}"))),
    };
    verify(Path::new(SSH_KEYGEN), bytes, &signature, &signers)
}

fn real(path: &Path) -> Result<std::path::PathBuf, GateError> {
    path.canonicalize()
        .map_err(|e| tool(format!("cannot resolve {}: {e}", path.display())))
}

fn read(path: &Path) -> Result<Vec<u8>, GateError> {
    host::read_regular(path).map_err(|e| tool(format!("cannot read {}: {e}", path.display())))
}

/// Verify `signature` over `bytes` with the keys in `signers`.
///
/// What: works on private copies of the signature and the list, so both
/// `ssh-keygen` runs read the same content.
/// Test: `only_the_pinned_key_over_the_exact_bytes_verifies`.
fn verify(
    program: &Path,
    bytes: Vec<u8>,
    signature: &[u8],
    signers: &[u8],
) -> Result<Verified, GateError> {
    let dir = host::private_dir()?;
    let (sig, list) = (dir.path().join("sig"), dir.path().join("signers"));
    for (path, content) in [(&sig, signature), (&list, signers)] {
        std::fs::write(path, content)
            .map_err(|e| tool(format!("cannot write a temporary file: {e}")))?;
    }

    let mut find = keygen(program, "find-principals", &sig, &list);
    find.stdin(std::process::Stdio::null());
    let found = run(find, None)?;
    if !found.status.success() {
        return Err(refuse(1, "the signing key is not in the signer list"));
    }
    let principal = String::from_utf8_lossy(&found.stdout);
    let principal = principal.trim_end_matches('\n').to_owned();
    let plain = |c: char| c.is_ascii_alphanumeric() || "._@+-".contains(c);
    if principal.is_empty() || principal.starts_with('-') || !principal.chars().all(plain) {
        return Err(refuse(
            1,
            "the signer list must give the signing key one plain name",
        ));
    }

    let mut check = keygen(program, "verify", &sig, &list);
    check.args(["-I", &principal, "-n", NAMESPACE]);
    let checked = run(check, Some(bytes.clone()))?;
    if !checked.status.success() {
        return Err(refuse(1, "signature does not verify"));
    }
    let fingerprint = String::from_utf8_lossy(&checked.stdout)
        .split_whitespace()
        .find(|word| word.starts_with("SHA256:"))
        .ok_or_else(|| tool("ssh-keygen printed no key fingerprint"))?
        .to_owned();
    Ok(Verified {
        bytes,
        principal,
        fingerprint,
    })
}

fn keygen(program: &Path, action: &str, sig: &Path, list: &Path) -> Command {
    let mut cmd = Command::new(program);
    cmd.env_clear()
        .env("LC_ALL", "C")
        .args(["-Y", action, "-s"])
        .arg(sig)
        .arg("-f")
        .arg(list);
    cmd
}

fn run(cmd: Command, input: Option<Vec<u8>>) -> Result<Ended, GateError> {
    host::run("ssh-keygen", cmd, input, TIMEOUT, MAX_OUTPUT)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway-test-key in a temporary directory, deleted with it.
    struct Signer {
        dir: tempfile::TempDir,
    }

    impl Signer {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let status = Command::new(SSH_KEYGEN)
                .args(["-q", "-t", "ed25519", "-N", "", "-C", "throwaway-test-key"])
                .arg("-f")
                .arg(dir.path().join("key"))
                .status()
                .expect("ssh-keygen runs");
            assert!(status.success());
            Self { dir }
        }

        fn sign(&self, bytes: &[u8], namespace: &str) -> Vec<u8> {
            let file = self.dir.path().join("message");
            std::fs::write(&file, bytes).expect("write");
            let _ = std::fs::remove_file(self.dir.path().join("message.sig"));
            let status = Command::new(SSH_KEYGEN)
                .args(["-q", "-Y", "sign", "-n", namespace, "-f"])
                .arg(self.dir.path().join("key"))
                .arg(&file)
                .stdin(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("ssh-keygen runs");
            assert!(status.success());
            std::fs::read(self.dir.path().join("message.sig")).expect("signature")
        }

        fn list(&self, principal: &str) -> Vec<u8> {
            let public = std::fs::read_to_string(self.dir.path().join("key.pub")).expect("pub");
            format!("{principal} namespaces=\"trusty-rules\" {public}").into_bytes()
        }
    }

    fn try_verify(bytes: &[u8], sig: &[u8], list: &[u8]) -> Result<Verified, GateError> {
        verify(Path::new(SSH_KEYGEN), bytes.to_vec(), sig, list)
    }

    #[track_caller]
    fn refused(result: Result<Verified, GateError>, needle: &str) {
        let error = result.expect_err("must refuse");
        assert_eq!(error.exit_code(), 1, "{error}");
        assert!(error.to_string().contains(needle), "{needle}: {error}");
    }

    #[test]
    fn only_the_pinned_key_over_the_exact_bytes_verifies() {
        let (owner, other) = (Signer::new(), Signer::new());
        let list = owner.list("rules-signer");
        let sig = owner.sign(b"rule", NAMESPACE);

        let good = try_verify(b"rule", &sig, &list).expect("verifies");
        assert_eq!(good.principal, "rules-signer");
        assert!(good.fingerprint.starts_with("SHA256:"));

        refused(try_verify(b"rulf", &sig, &list), "does not verify");
        refused(
            try_verify(b"rule", &other.sign(b"rule", NAMESPACE), &list),
            "not in the signer list",
        );
        refused(
            try_verify(b"rule", &owner.sign(b"rule", "file"), &list),
            "REFUSE check 1",
        );
        refused(try_verify(b"rule", b"", &list), "REFUSE check 1");
        refused(try_verify(b"rule", &sig, b""), "REFUSE check 1");
        refused(
            try_verify(b"rule", &sig, &owner.list("*")),
            "one plain name",
        );
    }

    #[test]
    fn a_missing_ssh_keygen_is_a_tool_error() {
        let none = Path::new("/nonexistent/ssh-keygen");
        let error = verify(none, b"rule".to_vec(), b"", b"").expect_err("cannot run");
        assert_eq!(error.exit_code(), 2);
    }
}
