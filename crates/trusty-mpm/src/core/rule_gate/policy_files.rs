//! The adapter and scenario files of a policy, checked against their digests.
//!
//! What: [`load`] reads every listed file once, compares its SHA-256 with the
//! signed one and keeps the bytes, so what runs is what was checked. A file
//! under `adapter/` or `scenarios/` that is not listed is refused.
//! Test: this file's unit tests.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read as _};
use std::path::Path;

use sha2::{Digest as _, Sha256};

use super::error::{GateError, refuse, refuse_all, tool};
use super::host::{open_regular, read_regular};
use super::policy::{Input, Ruleset};

/// The verified policy files.
#[derive(Debug)]
pub struct PolicyFiles {
    /// Policy-relative path to bytes, for the adapter.
    pub adapter: BTreeMap<String, Vec<u8>>,
    /// Every scenario input, in file order.
    pub scenarios: Vec<Input>,
}

/// SHA-256 of `bytes` as lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// SHA-256 of the file at `path`; an unreadable file is a tool error.
pub fn sha256_of_file(path: &Path) -> Result<String, GateError> {
    let fail = |e: std::io::Error| tool(format!("cannot read {}: {e}", path.display()));
    let mut file = open_regular(path).map_err(fail)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut chunk).map_err(fail)?;
        if read == 0 {
            return Ok(hex::encode(hasher.finalize()));
        }
        hasher.update(&chunk[..read]);
    }
}

/// Read and verify the files `rules` lists in `policy`.
///
/// Test: `an_edited_missing_or_unlisted_file_is_refused`.
pub fn load(policy: &Path, rules: &Ruleset) -> Result<PolicyFiles, GateError> {
    let mut findings = Vec::new();
    let adapter = read_folder(policy, "adapter", &rules.adapter, &mut findings)?;
    let scenarios = read_folder(policy, "scenarios", &rules.scenarios, &mut findings)?;
    if !findings.is_empty() {
        return Err(refuse_all(1, findings));
    }
    let mut inputs = Vec::new();
    for (path, bytes) in &scenarios {
        let file: Vec<Input> = serde_json::from_slice(bytes)
            .map_err(|e| refuse(1, format!("{path} is not a JSON list of inputs: {e}")))?;
        inputs.extend(file);
    }
    Ok(PolicyFiles {
        adapter,
        scenarios: inputs,
    })
}

fn read_folder(
    policy: &Path,
    folder: &str,
    listed: &BTreeMap<String, String>,
    findings: &mut Vec<String>,
) -> Result<BTreeMap<String, Vec<u8>>, GateError> {
    let mut files = BTreeMap::new();
    for (path, digest) in listed {
        match read_regular(&policy.join(path)) {
            Ok(bytes) if sha256_hex(&bytes) == *digest => {
                files.insert(path.clone(), bytes);
            }
            Ok(_) => findings.push(format!("{path} does not match its signed digest")),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                findings.push(format!("{path} is listed but missing"));
            }
            Err(e) => return Err(tool(format!("cannot read {path}: {e}"))),
        }
    }
    let root = policy.join(folder);
    if !root.exists() {
        return Ok(files);
    }
    for entry in walkdir::WalkDir::new(&root).sort_by_file_name() {
        let entry = entry.map_err(|e| tool(format!("cannot list {folder}/: {e}")))?;
        if entry.file_type().is_dir() {
            continue;
        }
        let path = entry.path().strip_prefix(policy).unwrap_or(entry.path());
        let name = path.to_str();
        // A symlink, like any other non-file, is never a listed file.
        if !entry.file_type().is_file() || !name.is_some_and(|n| listed.contains_key(n)) {
            findings.push(format!("{} is not a listed file", path.display()));
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::super::policy::{parse, tests::sample};
    use super::*;

    /// A policy folder with the sample's two files, and its ruleset.
    fn fixture() -> (tempfile::TempDir, Ruleset) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut rules = parse(sample().as_bytes()).expect("sample");
        for (path, body) in [
            ("adapter/run.sh", "exit 0\n"),
            ("scenarios/more.json", r#"[{"weight_kg":6,"kind":"gift"}]"#),
        ] {
            let file = dir.path().join(path);
            std::fs::create_dir_all(file.parent().expect("parent")).expect("mkdir");
            std::fs::write(&file, body).expect("write");
            let map = if path.starts_with("adapter") {
                &mut rules.adapter
            } else {
                &mut rules.scenarios
            };
            map.insert(path.to_owned(), sha256_hex(body.as_bytes()));
        }
        (dir, rules)
    }

    #[track_caller]
    fn refused(policy: &Path, rules: &Ruleset, needle: &str) {
        let error = load(policy, rules).expect_err("must refuse");
        assert_eq!(error.exit_code(), 1, "{error}");
        assert!(error.to_string().contains(needle), "{error}");
    }

    #[test]
    fn matching_files_load() {
        let (dir, rules) = fixture();
        let files = load(dir.path(), &rules).expect("loads");
        assert_eq!(files.adapter["adapter/run.sh"], b"exit 0\n");
        assert_eq!(files.scenarios.len(), 1);
    }

    #[test]
    fn an_edited_missing_or_unlisted_file_is_refused() {
        let (dir, rules) = fixture();
        let extra = dir.path().join("adapter/extra.sh");
        std::fs::write(&extra, "x").expect("write");
        refused(dir.path(), &rules, "adapter/extra.sh is not a listed file");
        std::fs::remove_file(&extra).expect("remove");

        let script = dir.path().join("adapter/run.sh");
        std::fs::write(&script, "exit 1\n").expect("write");
        refused(dir.path(), &rules, "does not match its signed digest");
        std::fs::remove_file(&script).expect("remove");
        refused(dir.path(), &rules, "listed but missing");
    }

    #[test]
    fn a_file_digest_equals_the_digest_of_its_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("a");
        let bytes = vec![7u8; 200_000];
        std::fs::write(&path, &bytes).expect("write");
        assert_eq!(sha256_of_file(&path).expect("reads"), sha256_hex(&bytes));
        assert_eq!(
            sha256_of_file(&dir.path().join("none"))
                .expect_err("missing")
                .exit_code(),
            2
        );
    }
}
