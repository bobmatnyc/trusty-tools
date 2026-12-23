//! #12298: the `relay` port replays the goldens recorded from the frozen Architect relay scripts.
//!
//! Why: `relay_provenance.py`'s contract is its stdout, stderr, exit code and
//! `relay-provenance.jsonl` line per relay; the port must keep every one.
//! What: `tests/fixtures/relay_provenance/gen.py` ran the frozen script on
//! SYNTHETIC relays and dashboard store documents, from the Architect scripts
//! at freeze `a0c198320b5f20b01194ef8771a703a51ccd77e0` (2026-12-07; both
//! relay scripts' last content commit is `ab76d5d5a0`, 2026-11-15). The
//! dependencies it reached are recorded by blob: `relay_supersession.py` @
//! `ab76d5d5a0` (stable), `dashboard_qual.py` @ `7d867e01f7` (stable),
//! `dashboard_il.py` @ `3e77a1d1e6` (stable), and the CHANGING
//! `dashboard_store.py` @ `12f8efcc8b` (2026-12-07) and
//! `pending_hook_dedupe.py` @ `46b4c60a96` (2026-12-04), which at the freeze
//! has no `owner_turns_path`, so a `chat` cite crashes. Each case is rebuilt
//! here in a temp dir (`checkout/`, `work/`, the case files) and the port
//! runs with the case's environment, `{tmp}` replaced by the temp dir.
//! Compared per case: stdout bytes, stderr (an exit-1 crash as its last
//! traceback line; the temp dir as `{tmp}`), exit code, and the log file's
//! text with `at` fixed to the golden's `at`. No `python3` is needed.
//! #12298 (4b): the `ledger-` provenance cases give the supersession step
//! ledgers to read, so their outcome depends on it; the temp dir in stdout
//! and the log is `{tmp}` too. `tests/fixtures/relay_supersession/gen.py`
//! recorded `ledger_items()`, `superseded()` and `touches()` of the frozen
//! `relay_supersession.py` on SYNTHETIC ledgers and a store document.
//! Test: `relay_provenance_golden_replays_against_the_port`,
//! `relay_provenance_golden_records_its_source`,
//! `relay_provenance_is_unreachable_from_live_entry_points`,
//! `relay_supersession_golden_replays_against_the_port`.
#![cfg(unix)]

mod golden_source;

use std::path::{Path, PathBuf};

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::relay::ledger::{Item, ledger_items};
use trusty_architect::relay::supersession::{superseded, touches};
use trusty_architect::relay::{Context, RelayError, main};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every `relay_provenance` golden case, in `gen.py` order (#12298).
const PROVENANCE_CASES: [&str; 93] = [
    "usage-no-args",
    "usage-help",
    "usage-wrong-verb",
    "usage-empty-session",
    "usage-empty-text",
    "usage-extra-arg",
    "no-label-passes",
    "claim-other-spelling",
    "claim-lowercase-label",
    "claim-plural-caseless",
    "lead-text-refused",
    "lead-marker-passes",
    "lead-architect-label-passes",
    "slot-directive-refused",
    "slot-too-long-is-a-claim",
    "slot-time-without-z-refused",
    "slot-ids-pass",
    "slot-words-pass",
    "slot-digit-free-id-refused",
    "slot-via-lowercase-refused",
    "slot-four-names-refused",
    "slot-name-shapes-pass",
    "no-quote-refused",
    "no-cite-refused",
    "text-after-cite-refused",
    "tail-punctuation-passes",
    "next-label-after-cite-passes",
    "palace-cite-refused",
    "bad-cite-form-refused",
    "chat-cite-crashes",
    "chat-cite-seconds-crashes",
    "dashboard-no-document",
    "dashboard-answer-passes",
    "answer-note-not-owner",
    "only-answer-note",
    "item-notes-pass",
    "item-steer-passes",
    "il-steer-passes",
    "session-command-passes",
    "goal-done-note-passes",
    "quote-not-in",
    "quote-word-boundary",
    "short-quote-refused",
    "short-quote-whole-turn",
    "ellipsis-passes",
    "ellipsis-negation-refused",
    "ellipsis-contraction-split-passes",
    "ellipsis-later-clean-placement",
    "quote-pair-gap-negation",
    "quote-pair-separate-turns",
    "quote-pair-joined-by-ellipsis",
    "nfkc-and-case-fold",
    "casefold-sharp-s",
    "curly-quotes-in-relay",
    "curly-apostrophe-in-turn",
    "long-quote-cut-at-60",
    "qualified-own-sid",
    "qualified-other-sid",
    "qualified-unknown-store",
    "default-root-is-s14",
    "default-root-own-sid",
    "alias-rule-resolves",
    "alias-own-document-wins",
    "document-corrupt-skipped",
    "document-not-object",
    "document-bom-skipped",
    "jsonl-beside-dir-skipped",
    "duplicate-key-last-wins",
    "two-labels-pass",
    "second-label-refused",
    "bad-dashboard-format",
    "bad-dashboard-schema",
    "default-log-path",
    "log-dir-is-a-file",
    "log-path-is-a-dir",
    "log-path-bare-name",
    // #12298 (4b): the cases that reach the supersession step with ledgers to read.
    "ledger-not-superseded-passes",
    "ledger-superseded-refused",
    "ledger-superseded-two-hops-refused",
    "ledger-bounded-successor-flags",
    "ledger-until-passed-refused",
    "ledger-broken-link-refused",
    "ledger-cycle-refused",
    "ledger-superseded-label-relays-history",
    "ledger-null-link-crashes",
    "ledger-damage-off-chain-flags",
    "ledger-damage-on-chain-refused",
    "ledger-unreadable-schedule-refused",
    "ledger-unreadable-schedule-located-flags",
    "ledger-schedule-session-successor",
    "ledger-two-labels-damage-once",
    "ledger-refused-before-ledgers-read",
    "ledger-no-label-no-ledger-read",
];

/// Every `relay_supersession` golden case, in `gen.py` order (#12298).
const SUPERSESSION_CASES: [&str; 39] = [
    "no-ledger",
    "no-chain",
    "one-hop",
    "one-hop-bounded-flags",
    "one-hop-until-passed",
    "one-hop-until-unparsed",
    "two-hops",
    "two-hops-bounded-then-unbounded",
    "two-hops-all-bounded",
    "broken-link",
    "broken-mid-chain",
    "cycle",
    "self-loop",
    "superseded-by-null",
    "superseded-by-number",
    "superseded-by-list",
    "successor-not-owner-ruling",
    "successor-source-not-object",
    "refusal-wins",
    "last-id-wins",
    "unhashable-id",
    "other-field-of-same-turn",
    "quote-gone-falls-back-to-cite",
    "turn-gone-cite-text",
    "qualified-ledger-cite",
    "non-dashboard-cite-text",
    "chat-cite-raises",
    "chat-ledger-cite-raises",
    "unreadable-schedule",
    "unreadable-schedule-unlocated",
    "corrupt-schedule",
    "schedule-session-ledgers",
    "corrupt-state-on-chain",
    "state-not-object",
    "state-items-not-list",
    "state-is-a-directory",
    "archive-lines",
    "archive-only-no-state",
    "default-paths",
];

/// The frozen blobs the provenance golden must name (`git rev-parse <commit>:scripts/<name>`).
const PROVENANCE_BLOBS: [(&str, &str); 5] = [
    (
        "relay_provenance.py",
        "b806e8360eb954d6678d69cdd910593bc9301781",
    ),
    (
        "relay_supersession.py",
        "b77a3ada717df0303ba47866fb8343abbd434adb",
    ),
    (
        "pending_hook_dedupe.py",
        "6c02e3a37a6a186ad57c176d837a697662b8ad68",
    ),
    (
        "dashboard_qual.py",
        "94484ab98e7139eb57ab5d230f75580956a7106a",
    ),
    (
        "dashboard_store.py",
        "9eb23d192a4f1244fc739edad8d406907883145d",
    ),
];

fn golden(dir: &str) -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(dir)
        .join("golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str, E> {
    v.as_str()
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// The case names of a golden.
fn names(g: &Value) -> Result<Vec<String>, E> {
    g["cases"]
        .as_array()
        .ok_or("cases")?
        .iter()
        .map(|c| text(&c["name"], "name").map(str::to_owned))
        .collect()
}

/// Writes the case's files (`{tmp}` in a file's text is the temp dir) and directories under `tmp`.
fn lay_out(case: &Value, tmp: &Path, tmp_text: &str) -> R {
    for (rel, body) in case["files"].as_object().ok_or("files")? {
        let path = tmp.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, text(body, "file text")?.replace("{tmp}", tmp_text))?;
    }
    for d in case["dirs"].as_array().ok_or("dirs")? {
        std::fs::create_dir_all(tmp.join(text(d, "dir")?))?;
    }
    Ok(())
}

/// One case rebuilt in a temp dir: `checkout/scripts`, `work`, the case files, and its environment.
struct Case {
    _dir: tempfile::TempDir,
    tmp: PathBuf,
    tmp_text: String,
    checkout: PathBuf,
    work: PathBuf,
    env: Vec<(String, String)>,
}

impl Case {
    fn new(case: &Value) -> Result<Case, E> {
        let dir = tempfile::tempdir()?;
        let tmp: PathBuf = dir.path().to_path_buf();
        let tmp_text = tmp.to_str().ok_or("temp path is not UTF-8")?.to_owned();
        let checkout = tmp.join("checkout");
        let work = tmp.join("work");
        std::fs::create_dir_all(checkout.join("scripts"))?;
        std::fs::create_dir_all(&work)?;
        lay_out(case, &tmp, &tmp_text)?;
        let mut env: Vec<(String, String)> = Vec::new();
        for (k, v) in case["env"].as_object().ok_or("env")? {
            env.push((k.clone(), text(v, "env value")?.replace("{tmp}", &tmp_text)));
        }
        Ok(Case {
            _dir: dir,
            tmp,
            tmp_text,
            checkout,
            work,
            env,
        })
    }
}

#[test]
fn relay_provenance_golden_replays_against_the_port() -> R {
    let g = golden("relay_provenance")?;
    // #12298: every case is pinned by name, so one dropped, filtered or added fails here.
    assert_eq!(
        names(&g)?,
        PROVENANCE_CASES,
        "the golden's case set changed"
    );
    let at = text(&g["at"], "at")?;
    for case in g["cases"].as_array().ok_or("cases")? {
        let name = text(&case["name"], "name")?;
        let Case {
            _dir,
            tmp,
            tmp_text,
            checkout,
            work,
            env,
        } = Case::new(case)?;
        let args = case["args"]
            .as_array()
            .ok_or("args")?
            .iter()
            .map(|a| text(a, "arg").map(str::to_owned))
            .collect::<Result<Vec<String>, E>>()?;
        let got = main(&Context {
            args: &args,
            checkout: &checkout,
            cwd: &work,
            env: &env,
            at,
        });
        // #12298: a damaged ledger names its temp path in stdout, stderr and the log.
        let stdout = String::from_utf8(got.stdout.clone())?.replace(&tmp_text, "{tmp}");
        let stderr = String::from_utf8(got.stderr.clone())?.replace(&tmp_text, "{tmp}");
        assert_eq!(
            stdout,
            text(&case["stdout"], "stdout")?,
            "{name}: stdout (stderr: {stderr})"
        );
        assert_eq!(stderr, text(&case["stderr"], "stderr")?, "{name}: stderr");
        assert_eq!(
            Some(i64::from(got.code)),
            case["exit"].as_i64(),
            "{name}: exit"
        );
        let log = match case["log_file"].as_str() {
            Some(rel) => std::fs::read_to_string(tmp.join(rel))
                .ok()
                .map(|l| l.replace(&tmp_text, "{tmp}")),
            None => None,
        };
        assert_eq!(log.as_deref(), case["log"].as_str(), "{name}: log");
    }
    Ok(())
}

#[test]
fn relay_provenance_golden_records_its_source() -> R {
    let g = golden("relay_provenance")?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for (script, blob) in PROVENANCE_BLOBS {
        assert_eq!(
            g["source"]["scripts"][script].as_str(),
            Some(blob),
            "{script} is not recorded at its frozen blob"
        );
    }
    Ok(())
}

/// Lower-case hex of `bytes` (`bytes.hex()`).
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why: `relay_supersession.py`'s contract is what `ledger_items()`,
/// `superseded()` and `touches()` return; the relay check acts on each (#12298).
/// What: per case of `tests/fixtures/relay_supersession/golden.json`, rebuilt
/// in a temp dir: the items' JSON text, every damage record (path, reason,
/// raw bytes as hex), then the verdict (refuse, message, sorted chain reprs,
/// located) or the exception line, and `touches` per damage record.
#[test]
fn relay_supersession_golden_replays_against_the_port() -> R {
    let g = golden("relay_supersession")?;
    assert_eq!(
        names(&g)?,
        SUPERSESSION_CASES,
        "the golden's case set changed"
    );
    assert_eq!(source_problems(&g), Vec::<String>::new());
    assert_eq!(
        g["source"]["scripts"]["relay_supersession.py"].as_str(),
        Some(PROVENANCE_BLOBS[1].1),
        "relay_supersession.py is not recorded at its frozen blob"
    );
    for case in g["cases"].as_array().ok_or("cases")? {
        let name = text(&case["name"], "name")?;
        let c = Case::new(case)?;
        let ctx = Context {
            args: &[],
            checkout: &c.checkout,
            cwd: &c.work,
            env: &c.env,
            at: "",
        };
        let untmp = |s: &str| s.replace(&c.tmp_text, "{tmp}");
        let (items, damage) = ledger_items(&ctx);
        let listed: Vec<String> = items.iter().map(Item::json).collect();
        assert_eq!(
            untmp(&format!("[{}]", listed.join(", "))),
            text(&case["items"], "items")?,
            "{name}: items"
        );
        let want = case["damage"].as_array().ok_or("damage")?;
        assert_eq!(damage.len(), want.len(), "{name}: damage count {damage:?}");
        for (d, w) in damage.iter().zip(want) {
            assert_eq!(
                untmp(&d.path),
                text(&w["path"], "path")?,
                "{name}: damage path"
            );
            assert_eq!(
                untmp(&d.reason),
                text(&w["reason"], "reason")?,
                "{name}: damage reason"
            );
            let raw = d.raw.as_deref().map(hex);
            assert_eq!(raw.as_deref(), w["raw"].as_str(), "{name}: damage raw");
        }
        let cite = text(&case["cite"], "cite")?;
        let quotes = case["quotes"]
            .as_array()
            .ok_or("quotes")?
            .iter()
            .map(|q| text(q, "quote").map(str::to_owned))
            .collect::<Result<Vec<String>, E>>()?;
        let now = case["now_us"].as_i64().ok_or("now_us")?;
        let want = &case["superseded"];
        match superseded(&ctx, cite, &quotes, &items, now) {
            Ok(s) => {
                assert_eq!(Some(s.refuse), want["refuse"].as_bool(), "{name}: refuse");
                assert_eq!(
                    s.message.as_deref(),
                    want["message"].as_str(),
                    "{name}: message"
                );
                let chain: Vec<Value> = s.chain_reprs().into_iter().map(Value::String).collect();
                assert_eq!(Some(&chain), want["chain"].as_array(), "{name}: chain");
                assert_eq!(
                    Some(s.located),
                    want["located"].as_bool(),
                    "{name}: located"
                );
                let mut got = Vec::new();
                for d in &damage {
                    got.push(Value::Bool(touches(d, cite, &s)?));
                }
                assert_eq!(Some(&got), case["touches"].as_array(), "{name}: touches");
            }
            Err(RelayError::Crash(line)) => {
                assert_eq!(Some(line.as_str()), want["error"].as_str(), "{name}: error");
                assert!(case["touches"].is_null(), "{name}: touches");
            }
            Err(e) => return Err(format!("{name}: unexpected refusal {e}").into()),
        }
    }
    Ok(())
}

/// Every file under `dir`, recursively.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            files_under(&p, out);
        } else {
            out.push(p);
        }
    }
}

/// True when `code` names the `relay` module by path: `relay::` or `::relay`
/// with no identifier character joined to `relay` (so `tag_relay::` is not one).
fn names_relay(code: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let b: Vec<char> = code.chars().collect();
    let word: Vec<char> = "relay".chars().collect();
    (0..b.len()).any(|i| {
        if !b[i..].starts_with(&word) {
            return false;
        }
        let before_ok = i == 0 || !ident(b[i - 1]);
        let after = i + word.len();
        let after_ok = after >= b.len() || !ident(b[after]);
        let path_after = b[after..].starts_with(&[':', ':']);
        let path_before = i >= 2 && b[i - 2] == ':' && b[i - 1] == ':';
        before_ok && after_ok && (path_after || path_before)
    })
}

/// Fails on any file under `src/` outside `src/relay/` that names the port by
/// path in its non-test code; `lib.rs` may declare it once.
fn assert_relay_unreachable(port_file: &str) {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let port = src.join("relay");
    let decl = src.join("lib.rs");
    assert!(
        port.join(port_file).is_file(),
        "the port lives at src/relay/{port_file}"
    );
    for live in ["bin", "sched", "poller", "hooks"] {
        assert!(src.join(live).is_dir(), "the walk covers src/{live}");
    }
    let mut files = Vec::new();
    files_under(&src, &mut files);
    assert!(files.len() > 50, "the walk found the sources");
    assert!(
        !files.iter().any(|p| p.starts_with(src.join("bin"))
            && p.file_name()
                .is_some_and(|n| n.to_string_lossy().contains("relay"))),
        "the port has no binary in this slice"
    );
    let offenders: Vec<String> = files
        .iter()
        .filter(|p| !p.starts_with(&port))
        .filter(|p| {
            // #12298: an unreadable source fails the guard, never passes it.
            let bytes = std::fs::read(p).unwrap_or_else(|e| panic!("read {}: {e}", p.display()));
            let whole = String::from_utf8_lossy(&bytes);
            let code: &str = if **p == decl {
                &whole
            } else {
                whole.split("#[cfg(test)]").next().unwrap_or_default()
            };
            let mut t: String = code
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            if **p == decl {
                assert_eq!(
                    t.matches("pub mod relay;").count(),
                    1,
                    "lib.rs declares the port once"
                );
                t = t.replacen("pub mod relay;", "", 1);
            }
            names_relay(&t)
        })
        .map(|p| p.display().to_string())
        .collect();
    assert!(
        offenders.is_empty(),
        "live callers of the relay port (#12298): {offenders:?}"
    );
}

#[test]
fn relay_provenance_is_unreachable_from_live_entry_points() {
    assert_relay_unreachable("mod.rs");
    // #12298 (4b): the supersession port stays unwired too.
    assert_relay_unreachable("supersession.rs");
    assert_relay_unreachable("ledger.rs");
}
