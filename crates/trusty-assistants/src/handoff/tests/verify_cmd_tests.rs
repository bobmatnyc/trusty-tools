//! `ta handoff verify` and its nonce store (#13006, Df0 D2). Every key,
//! clock, account and store path is a seam: no test reads the Keychain or
//! the real clock. `TEST_KEY` is a test-only key.

use std::path::Path;
use std::time::Duration;

use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;

use super::super::nonce_store::{KEEP_SECS, NONCE_FILE, NonceStore};
use super::super::proof::{ApprovalProof, Binding, Claims, Nonce, ProofKey, canonical, seal};
use super::super::verify_cmd::{MAX_STDIN_BYTES, Reason, VerifyEnv, run_with};
use super::proof_tests::{MESSAGE, arch};
use super::{NOW, TEST_KEY};

/// The nonce every fixture proof carries, and its hex.
const NONCE: [u8; 32] = [9; 32];

fn nonce_hex() -> String {
    hex(&NONCE)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A proof for `binding`, account `owner`, assistant `assistant`, key `k`,
/// sealed under the test-only key at [`NOW`].
fn sealed(assistant: &str, binding: Binding<'_>) -> ApprovalProof {
    let nonce = Nonce::from_bytes(NONCE);
    let claims = Claims {
        sub: "owner",
        assistant,
        key: "k",
        iat: NOW,
        nonce: &nonce,
    };
    seal(&ProofKey::from_bytes(TEST_KEY), claims, binding).expect("seal")
}

/// Recompute `p.seal` under the test-only key, so a field `seal` never
/// writes (a wrong lifetime) still carries a matching seal.
fn reseal(p: &mut ApprovalProof) {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&TEST_KEY).expect("a 32-byte key");
    mac.update(&canonical(p));
    p.seal = hex(&mac.finalize().into_bytes());
}

fn wire(p: &ApprovalProof) -> String {
    p.to_wire().expect("wire")
}

/// The stdin object for `proof` and the call fields of [`arch`]`(MESSAGE)`.
fn stdin_for(proof: &str) -> Value {
    json!({
        "contract": 1,
        "aud": "architect",
        "proof": proof,
        "text": MESSAGE,
        "sender": "izzie",
        "kind": "question",
        "urgent": 0,
    })
}

/// The valid stdin bytes for the fixture proof.
fn valid() -> Vec<u8> {
    stdin_for(&wire(&sealed("izzie", arch(MESSAGE))))
        .to_string()
        .into_bytes()
}

/// `base` with member `name` set to `value`.
fn with(base: &Value, name: &str, value: Value) -> Vec<u8> {
    let mut v = base.clone();
    v[name] = value;
    v.to_string().into_bytes()
}

/// The fixture proof's wire JSON with member `name` set to `value`.
fn proof_with(name: &str, value: Value) -> String {
    let mut p: Value = serde_json::from_str(&wire(&sealed("izzie", arch(MESSAGE)))).expect("json");
    p[name] = value;
    p.to_string()
}

/// Everything one run reads besides stdin.
struct Setup {
    owner: Result<String, String>,
    key: Result<Option<ProofKey>, String>,
    now: i64,
    store: Result<NonceStore, String>,
    _dir: tempfile::TempDir,
}

impl Setup {
    /// Account `owner`, the test-only key, the clock at `NOW + 1`, and an
    /// empty store in a fresh directory.
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = NonceStore {
            path: dir.path().join(NONCE_FILE),
            lock_wait: Duration::from_secs(5),
        };
        Self {
            owner: Ok("owner".into()),
            key: Ok(Some(ProofKey::from_bytes(TEST_KEY))),
            now: NOW + 1,
            store: Ok(store),
            _dir: dir,
        }
    }

    fn store_path(&self) -> &Path {
        &self.store.as_ref().expect("store").path
    }

    /// Run the command over `input`: exit code, stdout, stderr.
    fn run(&self, input: &[u8]) -> (i32, String, String) {
        // `OwnerLookup` and `KeyRead` are `'static` trait objects: the
        // closures own clones instead of borrowing `self`.
        let (owned_owner, owned_key) = (self.owner.clone(), self.key.clone());
        let owner = move || owned_owner.clone();
        let key = move || owned_key.clone();
        let clock = || self.now;
        let env = VerifyEnv {
            owner: &owner,
            key: &key,
            clock: &clock,
            store: self.store.clone(),
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run_with(&env, &mut &input[..], &mut out, &mut err);
        let text = |b: Vec<u8>| String::from_utf8(b).expect("utf-8");
        (code, text(out), text(err))
    }
}

/// Assert one stdout line and no secret on stderr, then return the line.
fn line_of(run: &(i32, String, String), seal: &str) -> String {
    let (_, out, err) = run;
    assert!(
        out.ends_with('\n') && out.matches('\n').count() == 1,
        "{out:?}"
    );
    let (nonce, key) = (nonce_hex(), hex(&TEST_KEY));
    for secret in [seal, nonce.as_str(), MESSAGE, "add a retry", key.as_str()] {
        assert!(!err.contains(secret), "stderr leaks a secret: {err}");
    }
    out.trim_end().to_string()
}

/// Why: #13006 statement 1 — a proof sealed by the seal path verifies once;
/// the same stdin again is a replay.
/// Test: itself.
#[test]
fn a_sealed_proof_verifies_once_then_replays() {
    let setup = Setup::new();
    let input = valid();
    let seal = sealed("izzie", arch(MESSAGE)).seal;
    let first = setup.run(&input);
    assert_eq!((first.0, line_of(&first, &seal)), (0, "ok".to_string()));
    let again = setup.run(&input);
    assert_eq!(
        (again.0, line_of(&again, &seal)),
        (1, "fail replay".to_string())
    );
}

/// Why: #13006 statements 2 and 8 — every reason of the closed list comes
/// from its own input, with exit 1, one stdout line and no secret on stderr.
/// `internal` is reached through the account seam (a lookup that fails).
/// Test: itself.
#[test]
fn each_reason_is_produced_by_its_own_input() {
    let base = stdin_for(&wire(&sealed("izzie", arch(MESSAGE))));
    let good = wire(&sealed("izzie", arch(MESSAGE)));
    let mut long_life = sealed("izzie", arch(MESSAGE));
    long_life.exp += 1;
    reseal(&mut long_life);
    let plain = "no key line here";
    let tm = Binding {
        aud: "tm",
        ..arch(plain)
    };
    let no_key_line = json!({
        "contract": 1, "aud": "tm", "proof": wire(&sealed("izzie", tm)),
        "text": plain, "sender": "izzie", "kind": "question", "urgent": 0,
    });
    let other_assistant = stdin_for(&wire(&sealed("bot", arch(MESSAGE))));
    let padded = format!("{good}{}", " ".repeat(1100));
    let dup = good.replacen("{\"v\":2,", "{\"v\":2,\"v\":2,", 1);
    let float = good.replacen(&format!("\"iat\":{NOW}"), &format!("\"iat\":{NOW}.0"), 1);
    let good_seal = sealed("izzie", arch(MESSAGE)).seal;
    let upper = good.replacen(&good_seal, &good_seal.to_uppercase(), 1);
    let malformed = [
        proof_with("extra", json!(1)),
        proof_with("tier", json!(1)),
        proof_with("method", json!("remote")),
        proof_with("key", json!("a b")),
        padded,
        dup,
        float,
        upper,
    ];
    let mut cases: Vec<(Vec<u8>, Change, &str)> = malformed
        .iter()
        .map(|p| (with(&base, "proof", json!(p)), noop(), "malformed"))
        .collect();
    let to_string = |v: Value| v.to_string().into_bytes();
    cases.extend([
        (
            with(&base, "proof", json!(proof_with("v", json!(1)))),
            noop(),
            "version",
        ),
        (valid(), set(|s| s.owner = Ok("someone".into())), "sub"),
        (valid(), set(|s| s.key = Ok(None)), "key_unavailable"),
        (
            valid(),
            set(|s| s.key = Err("locked".into())),
            "key_unavailable",
        ),
        (
            with(
                &base,
                "proof",
                json!(proof_with("seal", json!("0".repeat(64)))),
            ),
            noop(),
            "bad_seal",
        ),
        (with(&base, "aud", json!("tm")), noop(), "aud"),
        (with(&base, "sender", json!("other")), noop(), "sender"),
        (to_string(other_assistant), noop(), "sender"),
        (with(&base, "kind", json!("fyi")), noop(), "kind"),
        (with(&base, "urgent", json!(1)), noop(), "urgent"),
        (
            with(&base, "text", json!(format!("{MESSAGE}!"))),
            noop(),
            "body_hash",
        ),
        (to_string(no_key_line), noop(), "key_line"),
        (
            with(&base, "proof", json!(wire(&long_life))),
            noop(),
            "lifetime",
        ),
        (valid(), set(|s| s.now = NOW + 120), "expired"),
        (valid(), set(|s| s.now = NOW - 31), "not_yet_valid"),
        (
            valid(),
            set(|s| s.store = Err("no data directory".into())),
            "store_error",
        ),
        (
            valid(),
            set(|s| s.owner = Err("uid 501 has no account".into())),
            "internal",
        ),
    ]);
    for (input, change, reason) in cases {
        let mut setup = Setup::new();
        change(&mut setup);
        let run = setup.run(&input);
        let seal = sealed("izzie", arch(MESSAGE)).seal;
        assert_eq!(line_of(&run, &seal), format!("fail {reason}"), "{reason}");
        assert_eq!(run.0, 1, "{reason}");
        if setup.store.is_ok() {
            assert!(
                !setup.store_path().exists(),
                "{reason}: a nonce was recorded"
            );
        }
    }
}

/// A change to a [`Setup`] before one run.
type Change = Box<dyn Fn(&mut Setup)>;

fn noop() -> Change {
    Box::new(|_| {})
}

fn set(f: impl Fn(&mut Setup) + 'static) -> Change {
    Box::new(f)
}

/// Why: #13006 — each word and exit code of the closed list.
/// Test: itself.
#[test]
fn every_reason_has_its_word_and_exit_code() {
    assert_eq!(
        (Reason::BadInput.as_str(), Reason::BadInput.exit_code()),
        ("malformed", 2)
    );
    assert_eq!(
        (Reason::Malformed.as_str(), Reason::Malformed.exit_code()),
        ("malformed", 1)
    );
    assert_eq!(
        (Reason::Internal.as_str(), Reason::Internal.exit_code()),
        ("internal", 1)
    );
}

/// Why: #13006 statement 3 — stdin that is not one contract-1 object exits 2
/// with `fail malformed`, and records nothing.
/// Test: itself.
#[test]
fn bad_stdin_exits_2_with_malformed() {
    let base = stdin_for(&wire(&sealed("izzie", arch(MESSAGE))));
    let mut missing = base.clone();
    missing.as_object_mut().expect("object").remove("kind");
    let good = String::from_utf8(valid()).expect("utf-8");
    let duplicate = good.replacen("{", "{\"urgent\":0,", 1);
    let mut over = valid();
    over.resize(MAX_STDIN_BYTES + 1, b' ');
    let cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"not json".to_vec(),
        b"[]".to_vec(),
        missing.to_string().into_bytes(),
        with(&base, "extra", json!(1)),
        duplicate.into_bytes(),
        with(&base, "contract", json!(2)),
        over,
    ];
    for input in cases {
        let setup = Setup::new();
        let run = setup.run(&input);
        let seal = sealed("izzie", arch(MESSAGE)).seal;
        assert_eq!(
            (run.0, line_of(&run, &seal)),
            (2, "fail malformed".into()),
            "{input:?}"
        );
        assert!(!setup.store_path().exists());
    }
}

/// Why: #13006 statement 4 — check and insert are one locked step: N parallel
/// verifications of one proof give exactly one `ok`.
/// Test: itself.
#[test]
fn parallel_verifications_accept_one_and_replay_the_rest() {
    const N: usize = 8;
    let setup = Setup::new();
    let input = valid();
    let lines: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = (0..N)
            .map(|_| scope.spawn(|| setup.run(&input).1))
            .collect();
        runs.into_iter()
            .map(|h| h.join().expect("thread"))
            .collect()
    });
    assert_eq!(
        lines.iter().filter(|l| *l == "ok\n").count(),
        1,
        "{lines:?}"
    );
    assert_eq!(
        lines.iter().filter(|l| *l == "fail replay\n").count(),
        N - 1
    );
}

/// Why: #13006 statement 5 — a proof failing any other check records no
/// nonce, so the correct stdin afterwards verifies.
/// Test: itself.
#[test]
fn a_failed_proof_never_burns_its_nonce() {
    let setup = Setup::new();
    let base = stdin_for(&wire(&sealed("izzie", arch(MESSAGE))));
    let wrong = setup.run(&with(&base, "text", json!("another text")));
    assert_eq!(wrong.1, "fail body_hash\n");
    let right = setup.run(&valid());
    assert_eq!((right.0, right.1.as_str()), (0, "ok\n"));
}

/// Why: #13006 statement 6 — the command never creates the key: an empty key
/// store is `key_unavailable`, the key seam has no write, and the store
/// stays empty.
/// Test: itself.
#[test]
fn a_missing_key_is_key_unavailable_and_creates_nothing() {
    let mut setup = Setup::new();
    setup.key = Ok(None);
    let run = setup.run(&valid());
    assert_eq!((run.0, run.1.as_str()), (1, "fail key_unavailable\n"));
    assert_eq!(setup.key, Ok(None));
    assert!(!setup.store_path().exists());
}

/// Why: #13006, off macOS — the D1 key store refuses there, so the real
/// key read is an error and the command answers `key_unavailable`.
/// Test: itself.
#[cfg(not(target_os = "macos"))]
#[test]
fn off_macos_the_key_read_is_unavailable() {
    let read = super::super::approval_gate::KeychainKeys.read_without_prompt();
    assert!(read.is_err(), "{read:?}");
}

/// Why: #13006 statement 7, the Fail-Open Check — an unreadable,
/// unlockable, unwritable or corrupt store is `store_error`, never `ok`.
/// Test: itself.
#[test]
fn every_store_failure_is_store_error_never_ok() {
    let breakers: [fn(&Path); 4] = [
        |p| std::fs::create_dir(p).expect("store as a directory"),
        |p| std::fs::create_dir(lock_of(p)).expect("lock as a directory"),
        |p| {
            let tmp = sibling(p, ".tmp");
            std::fs::create_dir(&tmp).expect("tmp dir");
            std::fs::write(tmp.join("x"), "x").expect("tmp entry");
        },
        |p| std::fs::write(p, "not a nonce line\n").expect("corrupt"),
    ];
    for breaker in breakers {
        let setup = Setup::new();
        breaker(setup.store_path());
        let run = setup.run(&valid());
        assert_eq!((run.0, run.1.as_str()), (1, "fail store_error\n"));
    }
    // A lock another holder keeps for the whole wait.
    let mut setup = Setup::new();
    if let Ok(store) = setup.store.as_mut() {
        store.lock_wait = Duration::ZERO;
    }
    let held = std::fs::File::create(lock_of(setup.store_path())).expect("lock file");
    fs4::FileExt::try_lock(&held).expect("hold the lock");
    let run = setup.run(&valid());
    assert_eq!((run.0, run.1.as_str()), (1, "fail store_error\n"));
}

fn sibling(p: &Path, suffix: &str) -> std::path::PathBuf {
    let mut name = p.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

fn lock_of(p: &Path) -> std::path::PathBuf {
    sibling(p, ".lock")
}

/// Why: #13006 statement 10 — an entry older than 150 s is pruned; a
/// younger one is kept and still blocks a replay. The file is owner-only.
/// Test: itself.
#[test]
fn old_entries_are_pruned_and_young_ones_block_a_replay() {
    let setup = Setup::new();
    let store = setup.store.as_ref().expect("store");
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    assert!(store.check_and_insert(&a, 1000).expect("insert"));
    assert!(!store.check_and_insert(&a, 1000 + KEEP_SECS).expect("check"));
    assert!(
        store
            .check_and_insert(&b, 1001 + KEEP_SECS)
            .expect("insert")
    );
    assert_eq!(
        store.entries().expect("entries"),
        vec![(b, 1001 + KEEP_SECS)]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&store.path)
            .expect("meta")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

/// Why: #13006 statement 9 — `\uXXXX` escapes, a surrogate pair included,
/// decode to the bytes that were sealed; a legal 4000-character text of
/// 3984 astral characters, fully escaped, fits the stdin limit and verifies.
/// Test: itself.
#[test]
fn escaped_text_verifies_against_the_raw_utf8_seal() {
    let short = "key: k\nrequest:\ncaf\u{e9} \u{1F600}".to_string();
    let long = format!("key: k\nrequest:\n{}", "\u{1F600}".repeat(3984));
    assert_eq!(long.chars().count(), 4000);
    for text in [short, long] {
        let proof = wire(&sealed("izzie", arch(&text)));
        let escaped: String = text.encode_utf16().map(|u| format!("\\u{u:04x}")).collect();
        assert!(escaped.contains("\\ud83d\\ude00"));
        let input = format!(
            "{{\"contract\":1,\"aud\":\"architect\",\"proof\":{},\"text\":\"{escaped}\",\
             \"sender\":\"izzie\",\"kind\":\"question\",\"urgent\":0}}",
            serde_json::to_string(&proof).expect("proof string")
        );
        assert!(input.len() <= MAX_STDIN_BYTES, "{}", input.len());
        let setup = Setup::new();
        let run = setup.run(input.as_bytes());
        assert_eq!((run.0, run.1.as_str()), (0, "ok\n"));
    }
}
