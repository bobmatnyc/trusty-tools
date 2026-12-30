//! #13629: `tm savings record read` prices a read from the session's model.
//!
//! Why: the document reader that runs the command knows neither the session's
//! model nor its price, so the command must find both and must never write a
//! guessed-at zero.
//! What: the real `tm` binary under a temp `$HOME` with no `ANTHROPIC_MODEL`;
//! the session's model is the record the statusline hook writes.
//! Test: this file IS the test.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use trusty_common::install_paths::{CONFIG_DIR_ENV, MPM_DIR_NAME};
use trusty_mpm::core::config::SONNET_DEFAULT_MODEL_ID;
use trusty_mpm::core::savings_divert::SESSION_MODEL_ENV;
use trusty_mpm::core::session_model::{record_session_model, session_model_path_in};

use super::common;

/// The default framework root under `home`, as the child resolves it.
fn root(home: &Path) -> PathBuf {
    home.join(MPM_DIR_NAME)
}

/// Record read `r-1` of session `sess-a`: 1000 tokens, 200 returned.
fn record_read(home: &Path, extra: &[&str]) -> Output {
    run(read_command(home).args(extra))
}

/// [`record_read`]'s command, before any price flag.
fn read_command(home: &Path) -> Command {
    let mut cmd = common::tm_command_in(home);
    cmd.env_remove(SESSION_MODEL_ENV)
        .env_remove(CONFIG_DIR_ENV)
        .current_dir(home)
        .args(["savings", "record", "read", "--session-id", "sess-a"])
        .args(["--read-id", "r-1", "--doc-version", "sha256-aaaa"])
        .args(["--form", "summary", "--full-tokens", "1000"])
        .args(["--returned-tokens", "200"]);
    cmd
}

fn run(cmd: &mut Command) -> Output {
    cmd.stdin(Stdio::null())
        .output()
        .expect("run tm savings record read")
}

/// The read failed, said `needle`, and left no row in `home`'s ledger.
fn assert_refused(home: &Path, out: &Output, needle: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "the read must fail: {err}");
    assert!(err.contains(needle), "want {needle:?}: {err}");
    assert!(rows(home).is_empty(), "no row may be written");
}

/// Put a directory where `sess-a`'s model record belongs, so no user reads it.
fn break_model_record(home: &Path) {
    let record = session_model_path_in(&root(home), "sess-a").expect("a safe id");
    std::fs::create_dir_all(record).expect("mkdir");
}

fn assert_ok(out: &Output, stdout: &str) {
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "exit {:?}: {err}", out.status.code());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), stdout, "{err}");
}

/// Every ledger row; none when no ledger was written.
fn rows(home: &Path) -> Vec<Value> {
    let ledger = trusty_mpm::core::savings::savings_log_in(&root(home));
    if !ledger.exists() {
        return Vec::new();
    }
    std::fs::read_to_string(ledger)
        .expect("read ledger")
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect()
}

fn assert_cost(row: &Value, usd: f64) {
    let got = row["cost_saved_usd"].as_f64().expect("cost");
    assert!((got - usd).abs() < 1e-12, "want {usd}, got {got}");
}

/// With no price given, the row carries the price of the session's exact
/// version (two Opus versions, two prices) and names the source.
#[test]
fn a_read_without_a_price_takes_the_session_models_price() {
    for (model, rate) in [("claude-opus-5-6", 4.0), ("claude-opus-4-1", 15.0)] {
        let home = tempfile::tempdir().expect("temp home");
        record_session_model(&root(home.path()), "sess-a", model);
        assert_ok(&record_read(home.path(), &[]), "recorded");
        let rows = rows(home.path());
        assert_eq!(rows.len(), 1, "{model}: {rows:?}");
        assert_eq!(rows[0]["model_source"], "statusline");
        assert_cost(&rows[0], 800.0 / 1_000_000.0 * rate);
    }
}

/// Before the first statusline render the config chain names the model, as it
/// does for a diversion, and the row says so.
#[test]
fn a_session_with_no_model_record_takes_the_config_chains_price() {
    let home = tempfile::tempdir().expect("temp home");
    assert_ok(&record_read(home.path(), &[]), "recorded");
    let rows = rows(home.path());
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["model_source"], "config-fallback");
    let price = trusty_common::inference::pricing(SONNET_DEFAULT_MODEL_ID).expect("priced");
    assert_cost(&rows[0], 800.0 / 1_000_000.0 * price.input);
}

/// A model named by the environment outranks the record, so a broken record
/// does not stop the read.
#[test]
fn a_pinned_model_does_not_need_the_record() {
    let home = tempfile::tempdir().expect("temp home");
    break_model_record(home.path());
    let out = run(read_command(home.path()).env(SESSION_MODEL_ENV, "claude-opus-4-1"));
    assert_ok(&out, "recorded");
    let rows = rows(home.path());
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["model_source"], "env");
    assert_cost(&rows[0], 800.0 / 1_000_000.0 * 15.0);
}

/// A caller price wins over the session's model, even one with no price, and
/// the row is the one written before the price became optional.
#[test]
fn a_caller_price_and_label_are_written_unchanged() {
    let home = tempfile::tempdir().expect("temp home");
    record_session_model(&root(home.path()), "sess-a", "acme-unpriced-1");
    let given = ["--input-per-million", "3", "--model-source", "caller"];
    assert_ok(&record_read(home.path(), &given), "recorded");
    let mut rows = rows(home.path());
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_cost(&rows[0], 800.0 / 1_000_000.0 * 3.0);
    let row = rows[0].as_object_mut().expect("object");
    row.remove("ts");
    row.remove("cost_saved_usd");
    assert_eq!(
        rows[0],
        json!({
            "session_id": "sess-a",
            "technique": "summarizer",
            "tokens_saved": 800,
            "tokens_before": 1000,
            "basis": "read: full 1000 tok - returned 200 tok, priced at $3 per Mtok input",
            "model_source": "caller",
            "surface": "tm", // #11034
            "kind": "read",
            "doc_version": "sha256-aaaa",
            "form": "summary",
            "read_id": "r-1",
            "estimated": false,
        })
    );
}

/// A model without one certain price fails closed and is named: an unknown
/// one, an unlisted Claude version, and Haiku 5.5 (priced by prompt size).
#[test]
fn a_model_with_no_known_price_writes_nothing_and_is_named() {
    for model in ["acme-unpriced-1", "claude-opus-5-7", "claude-haiku-5-5"] {
        let home = tempfile::tempdir().expect("temp home");
        record_session_model(&root(home.path()), "sess-a", model);
        assert_refused(home.path(), &record_read(home.path(), &[]), model);
    }
}

/// A record that exists and cannot be read is refused, never guessed around.
#[test]
fn an_unreadable_model_record_writes_nothing() {
    let home = tempfile::tempdir().expect("temp home");
    break_model_record(home.path());
    let out = record_read(home.path(), &[]);
    assert_refused(home.path(), &out, "cannot read the model record");
}

/// A broken `install.toml` leaves the managed root and the ledger unresolved.
/// Both resolve through the same config dir and the ledger is asked first, so
/// its refusal is the one shown.
#[test]
fn an_unresolved_managed_root_writes_nothing() {
    let home = tempfile::tempdir().expect("temp home");
    record_session_model(&root(home.path()), "sess-a", "claude-opus-5-6");
    let install = trusty_common::install_paths::install_file_path(home.path());
    std::fs::create_dir_all(install.parent().expect("parent")).expect("mkdir");
    std::fs::write(&install, "bogus = 1\n").expect("write install.toml");
    let out = record_read(home.path(), &[]);
    assert_refused(home.path(), &out, "resolve the savings ledger");
}

/// A label without the price it labels is refused before anything is written.
#[test]
fn a_model_source_without_a_price_writes_nothing() {
    let home = tempfile::tempdir().expect("temp home");
    record_session_model(&root(home.path()), "sess-a", "claude-opus-5-6");
    let out = record_read(home.path(), &["--model-source", "caller"]);
    assert_refused(home.path(), &out, "--input-per-million");
}

/// A retried `read_id` stays one row, at its first price, after a model switch.
#[test]
fn a_retried_read_is_written_once_after_the_model_changed() {
    let home = tempfile::tempdir().expect("temp home");
    record_session_model(&root(home.path()), "sess-a", "claude-opus-4-1");
    assert_ok(&record_read(home.path(), &[]), "recorded");
    record_session_model(&root(home.path()), "sess-a", "claude-sonnet-4-6");
    assert_ok(
        &record_read(home.path(), &[]),
        "already recorded; nothing written",
    );
    let rows = rows(home.path());
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_cost(&rows[0], 800.0 / 1_000_000.0 * 15.0);
}
