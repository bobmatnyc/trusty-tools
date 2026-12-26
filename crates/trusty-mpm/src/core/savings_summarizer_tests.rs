//! Tests for the summarizer savings rows and their signed net (#13629).
//!
//! Why: the net is signed and every other fold is positive-only, so the two
//! must be proven apart: the fixture's net is exact, and the existing folds
//! read the same figures with or without summarizer rows on the ledger.
//! What: temp-directory ledgers written line by line; rows built through
//! [`read_row`] and [`build_row`] with their `ts` pinned to fixed days.
//! Test: this file.

use super::*;
use crate::core::savings::{
    TECHNIQUE_COMPRESS, TECHNIQUE_DIVERT, TECHNIQUE_INSTRUCTION_COMPRESSION, fold_all,
    fold_session, fold_session_per_call, fold_sessions, fold_sessions_per_call, savings_log_in,
    session_row_percents, try_fold_per_call,
};
use crate::core::savings_status::{GroupBy, fold_status};

const SESSION: &str = "sess-a";
const RATE: f64 = 3.0; // USD per million input tokens
const DAY_1: &str = "2026-12-15";
const DAY_2: &str = "2026-12-16";

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-12
}

fn read(read_id: &str, form: &str, full: u64, returned: u64, day: &str) -> SummarizerRow {
    let mut row = read_row(&ReadMeasure {
        session_id: SESSION,
        read_id,
        doc_version: "sha256-aaaa",
        form,
        full_tokens: full,
        returned_tokens: returned,
        input_per_million: RATE,
        model_source: "",
        estimated: true,
    })
    .expect("a valid read row");
    row.row.ts = format!("{day}T10:00:00Z");
    row
}

fn build(doc_version: &str, session: &str, input: u64, output: u64, cost: f64) -> SummarizerRow {
    let mut row = build_row(&BuildMeasure {
        session_id: session,
        doc_version,
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
        model_source: "",
        estimated: true,
    })
    .expect("a valid build row");
    row.row.ts = format!("{DAY_2}T11:00:00Z");
    row
}

fn line(row: &impl serde::Serialize) -> String {
    serde_json::to_string(row).expect("serialise")
}

/// Fixture: one gain (1000 -> 200, +800) and one pass-through (500, 0) on day
/// 1; one loss (100 -> 300, -200) and one unused build (300 + 100 tok, $0.0012)
/// on day 2. At $3/Mtok: gain $0.0024, loss $0.0006.
fn fixture_lines() -> Vec<String> {
    vec![
        line(&read("r-gain", "summary", 1_000, 200, DAY_1)),
        line(&read("r-full", FORM_FULL, 500, 500, DAY_1)),
        line(&read("r-loss", "summary", 100, 300, DAY_2)),
        line(&build("sha256-unused", SESSION, 300, 100, 0.0012)),
    ]
}

fn window() -> Vec<String> {
    vec![DAY_2.to_string(), DAY_1.to_string()]
}

fn write_ledger(root: &Path, lines: &[String]) -> std::path::PathBuf {
    let ledger = savings_log_in(root);
    std::fs::create_dir_all(ledger.parent().expect("parent")).expect("mkdir");
    std::fs::write(&ledger, format!("{}\n", lines.join("\n"))).expect("write");
    ledger
}

fn today() -> chrono::NaiveDate {
    chrono::NaiveDate::parse_from_str(DAY_2, "%Y-%m-%d").expect("date")
}

/// Why: a pass-through must count as zero and a loss as negative, or the net
/// overstates what the summarizer saves.
#[test]
fn read_row_is_signed_full_minus_returned() {
    let gain = read("g", "summary", 1_000, 200, DAY_1);
    assert_eq!(gain.row.tokens_saved, 800);
    assert_eq!(gain.row.tokens_before, 1_000);
    assert!(close(gain.row.cost_saved_usd, 0.0024));
    let pass = read("p", FORM_FULL, 500, 500, DAY_1);
    assert_eq!(pass.row.tokens_saved, 0);
    assert!(close(pass.row.cost_saved_usd, 0.0));
    let loss = read("l", "summary", 100, 300, DAY_2);
    assert_eq!(loss.row.tokens_saved, -200);
    assert!(close(loss.row.cost_saved_usd, -0.0006));
    assert_eq!(loss.kind, SummarizerKind::Read);
    assert_eq!(loss.row.technique, TECHNIQUE_SUMMARIZER);
}

#[test]
fn build_row_is_negative_tokens_and_cost() {
    let row = build("v1", SESSION, 300, 100, 0.0012);
    assert_eq!(row.kind, SummarizerKind::Build);
    assert_eq!(row.row.tokens_saved, -400);
    assert_eq!(row.row.tokens_before, 0);
    assert!(close(row.row.cost_saved_usd, -0.0012));
    assert!(row.read_id.is_empty() && row.form.is_empty());
}

/// AC1: gain, pass-through, loss and an unused build give the signed net,
/// as a total and per day.
#[test]
fn fixture_net_is_signed_in_total_and_per_day() {
    let report = fold_summarizer(&fixture_lines().join("\n"), &window());
    let t = &report.total;
    assert_eq!(
        (t.gain_tokens, t.build_tokens, t.loss_tokens),
        (800, 400, 200)
    );
    assert_eq!(t.net_tokens, 200, "800 - 400 - 200");
    assert!(close(t.gain_usd, 0.0024) && close(t.build_usd, 0.0012));
    assert!(close(t.loss_usd, 0.0006) && close(t.net_usd, 0.0006));
    assert_eq!((t.reads, t.pass_through_reads, t.builds), (3, 1, 1));
    assert!(t.estimated);

    let days: Vec<(&str, i64)> = report
        .days
        .iter()
        .map(|d| (d.day.as_str(), d.net.net_tokens))
        .collect();
    assert_eq!(days, vec![(DAY_2, -600), (DAY_1, 800)], "newest day first");
    assert!(close(report.days[0].net.net_usd, -0.0018));
}

/// #13629 coverage: each summarizer line the fold does not count is skipped
/// with one reason; a line of another technique and a row dated outside the
/// window are neither counted nor skipped.
#[test]
fn fold_counts_each_skipped_summarizer_line_by_reason() {
    let full = line(&read("r-cut", "summary", 1_000, 200, DAY_1));
    let cut = full[..full.find("\"tokens_saved\"").expect("field")].to_string();
    let mut bad_form = read("r-form", "summary", 1_000, 200, DAY_2);
    bad_form.form = "sideways".to_string();
    let mut no_kind = serde_json::to_value(read("r-nokind", "summary", 9, 1, DAY_2)).expect("v");
    no_kind.as_object_mut().expect("object").remove("kind");
    let mut old_no_kind = no_kind.clone();
    old_no_kind["ts"] = serde_json::json!("2026-11-01T10:00:00Z");
    let other = line(&SavingsRow {
        ts: format!("{DAY_2}T09:00:00Z"),
        session_id: SESSION.to_string(),
        technique: TECHNIQUE_COMPRESS.to_string(),
        tokens_saved: 10,
        tokens_before: 20,
        cost_saved_usd: 0.0,
        basis: "not a summarizer row".to_string(),
        model_source: String::new(),
        ..SavingsRow::default()
    });
    let mut lines = fixture_lines();
    lines.extend([
        cut,                                                        // malformed
        no_kind.to_string(),                                        // malformed
        old_no_kind.to_string(),                                    // outside window
        line(&bad_form),                                            // invalid form
        line(&read("r-gain", "summary", 1_000, 200, DAY_2)),        // duplicate
        line(&read("r-gain", "summary", 1_000, 200, "2026-11-01")), // outside window
        other,                                                      // other technique
    ]);
    let report = fold_summarizer(&lines.join("\n"), &window());
    assert_eq!(
        report.skipped,
        SummarizerSkips {
            malformed: 2,
            invalid: 1,
            duplicate: 1
        }
    );
    assert_eq!(report.total.net_tokens, 200, "the fixture net stands");
    assert_eq!(report.total.rows(), 4);
}

/// #13629: an invalid row does not claim its once-key, so a later valid row
/// with the same `read_id` (or build `doc_version`) counts once, not as a
/// duplicate.
#[test]
fn an_invalid_row_does_not_claim_the_once_key_of_a_later_valid_row() {
    let mut bad_read = read("r-same", "summary", 1_000, 200, DAY_1);
    bad_read.form = "sideways".to_string();
    let mut bad_build = build("sha256-same", SESSION, 300, 100, 0.0012);
    bad_build.form = FORM_FULL.to_string();
    let lines = [
        line(&bad_read),
        line(&read("r-same", "summary", 1_000, 200, DAY_2)),
        line(&bad_build),
        line(&build("sha256-same", SESSION, 300, 100, 0.0012)),
    ];
    let report = fold_summarizer(&lines.join("\n"), &window());
    assert_eq!(
        report.skipped,
        SummarizerSkips {
            malformed: 0,
            invalid: 2,
            duplicate: 0
        }
    );
    assert_eq!(report.total.reads, 1, "the valid read counts once");
    assert_eq!(report.total.builds, 1, "the valid build counts once");
    assert_eq!(report.total.net_tokens, 800 - 400);
}

/// AC1, text: the total line and a day whose net is a loss.
#[test]
fn status_text_shows_the_summarizer_line_and_a_daily_loss() {
    let dir = tempfile::tempdir().expect("temp dir");
    write_ledger(dir.path(), &fixture_lines());
    let text = crate::core::savings_status::render_text(&fold_status(
        dir.path(),
        GroupBy::Tool,
        2,
        today(),
    ));
    assert!(
        text.contains(
            "summarizer (estimated): gain +800 tok, build -400 tok, loss -200 tok, net +200 tok ($0.0006)"
        ),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "  {DAY_2}  net -600 tok (-$0.0018), a loss  (reads 1, builds 1)"
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "  {DAY_1}  net +800 tok ($0.0024)  (reads 2, builds 0)"
        )),
        "{text}"
    );
}

/// AC1, JSON: the same signed figures under `summarizer`.
#[test]
fn status_json_carries_the_signed_net_total_and_per_day() {
    let dir = tempfile::tempdir().expect("temp dir");
    write_ledger(dir.path(), &fixture_lines());
    let json =
        serde_json::to_value(fold_status(dir.path(), GroupBy::Tool, 2, today())).expect("to json");
    let s = &json["summarizer"];
    assert_eq!(s["total"]["net_tokens"], 200);
    assert_eq!(s["total"]["loss_tokens"], 200);
    assert_eq!(s["total"]["build_tokens"], 400);
    assert_eq!(s["days"][0]["day"], DAY_2);
    assert_eq!(s["days"][0]["net"]["net_tokens"], -600);
    assert_eq!(s["days"][1]["net"]["net_tokens"], 800);
    assert!(s["days"][0]["net"]["net_usd"].as_f64().expect("f64") < 0.0);
}

/// AC2: every existing fold, the statusline's per-call figures and the
/// status compress groups read byte-identical output with summarizer rows on
/// the ledger. The gain row is positive, so before #13629 `fold_all` and
/// `fold_session` would have counted it.
#[test]
fn summarizer_rows_leave_every_existing_fold_unchanged() {
    let other = |technique: &str, tokens: i64, usd: f64| {
        line(&SavingsRow {
            ts: format!("{DAY_2}T09:00:00Z"),
            session_id: SESSION.to_string(),
            technique: technique.to_string(),
            tokens_saved: tokens,
            tokens_before: tokens.max(0) as u64 * 2,
            cost_saved_usd: usd,
            basis: format!("fixture {technique}"),
            model_source: String::new(),
            ..SavingsRow::default()
        })
    };
    let base = vec![
        other(TECHNIQUE_DIVERT, 5_000, 0.015),
        other(TECHNIQUE_COMPRESS, 1_200, 0.0036),
        other(TECHNIQUE_INSTRUCTION_COMPRESSION, 900, 0.0027),
    ];
    let mut with = base.clone();
    with.extend(fixture_lines());

    let a = tempfile::tempdir().expect("temp dir");
    let b = tempfile::tempdir().expect("temp dir");
    let (la, lb) = (write_ledger(a.path(), &base), write_ledger(b.path(), &with));
    let same = |what: &str, x: String, y: String| assert_eq!(x, y, "{what} moved");
    same(
        "fold_all",
        format!("{:?}", fold_all(&la)),
        format!("{:?}", fold_all(&lb)),
    );
    same(
        "fold_session",
        format!("{:?}", fold_session(&la, SESSION)),
        format!("{:?}", fold_session(&lb, SESSION)),
    );
    same(
        "fold_sessions",
        format!("{:?}", fold_sessions(&la)),
        format!("{:?}", fold_sessions(&lb)),
    );
    same(
        "fold_session_per_call",
        format!("{:?}", fold_session_per_call(&la, SESSION)),
        format!("{:?}", fold_session_per_call(&lb, SESSION)),
    );
    same(
        "fold_sessions_per_call",
        format!("{:?}", fold_sessions_per_call(&la)),
        format!("{:?}", fold_sessions_per_call(&lb)),
    );
    same(
        "session_row_percents",
        format!("{:?}", session_row_percents(&la, SESSION)),
        format!("{:?}", session_row_percents(&lb, SESSION)),
    );
    same(
        "try_fold_per_call",
        format!("{:?}", try_fold_per_call(&la)),
        format!("{:?}", try_fold_per_call(&lb)),
    );
    let ra = fold_status(a.path(), GroupBy::Tool, 2, today());
    let mut rb = fold_status(b.path(), GroupBy::Tool, 2, today());
    assert!(ra.summarizer.is_empty() && !rb.summarizer.is_empty());
    rb.summarizer = SummarizerReport::default();
    same("status report", format!("{ra:?}"), format!("{rb:?}"));
    assert!(!crate::core::savings_status::render_text(&ra).contains("summarizer"));
    let json = serde_json::to_value(&ra).expect("to json");
    assert!(json.get("summarizer").is_none(), "no key without rows");
}

/// AC3: a row carries numbers and opaque ids only — no path, title or text.
#[test]
fn a_row_holds_only_numbers_and_opaque_ids() {
    for row in [
        read("r-1", "summary", 10, 4, DAY_1),
        build("v1", SESSION, 3, 1, 0.0),
    ] {
        let value = serde_json::to_value(&row).expect("to json");
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "basis",
                "cost_saved_usd",
                "doc_version",
                "estimated",
                "form",
                "kind",
                "model_source",
                "read_id",
                "session_id",
                "surface", // #11034
                "technique",
                "tokens_before",
                "tokens_saved",
                "ts",
            ]
        );
        assert!(!row.row.basis.contains('/'), "{}", row.row.basis);
    }
}

#[test]
fn read_row_refuses_a_path_title_or_text() {
    let refused = |doc_version: &str, read_id: &str| {
        read_row(&ReadMeasure {
            session_id: SESSION,
            read_id,
            doc_version,
            form: "summary",
            full_tokens: 10,
            returned_tokens: 4,
            input_per_million: RATE,
            model_source: "",
            estimated: true,
        })
        .expect_err("must refuse")
    };
    for (doc_version, read_id, field) in [
        ("/Users/x/notes.md", "r-1", "doc_version"),
        ("Quarterly report", "r-1", "doc_version"),
        ("sha256-aaaa", "line one\nline two", "read_id"),
        ("", "r-1", "doc_version"),
    ] {
        assert_eq!(
            refused(doc_version, read_id),
            SummarizerRowError::NotOpaque { field }
        );
    }
}

/// AC3: a retried read (same `read_id`) is written once.
#[test]
fn a_retried_read_id_is_written_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = savings_log_in(dir.path());
    let first = read("r-retry", "summary", 1_000, 200, DAY_1);
    let mut retry = first.clone();
    retry.row.ts = format!("{DAY_2}T12:00:00Z");
    assert_eq!(
        record_once(&ledger, &first).expect("io"),
        AppendOnce::Appended
    );
    assert_eq!(
        record_once(&ledger, &retry).expect("io"),
        AppendOnce::AlreadyPresent
    );
    let other = read("r-other", "summary", 1_000, 200, DAY_1);
    assert_eq!(
        record_once(&ledger, &other).expect("io"),
        AppendOnce::Appended
    );
    let text = std::fs::read_to_string(&ledger).expect("read");
    assert_eq!(text.lines().count(), 2, "{text}");
}

/// AC3: a second build of one `doc_version` — even from another session — is
/// written once.
#[test]
fn a_second_build_of_one_doc_version_is_written_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = savings_log_in(dir.path());
    let first = build("v-same", SESSION, 300, 100, 0.0012);
    let again = build("v-same", "sess-b", 310, 90, 0.0013);
    assert_eq!(
        record_once(&ledger, &first).expect("io"),
        AppendOnce::Appended
    );
    assert_eq!(
        record_once(&ledger, &again).expect("io"),
        AppendOnce::AlreadyPresent
    );
    let next = build("v-next", SESSION, 300, 100, 0.0012);
    assert_eq!(
        record_once(&ledger, &next).expect("io"),
        AppendOnce::Appended
    );
    let text = std::fs::read_to_string(&ledger).expect("read");
    assert_eq!(text.lines().count(), 2, "{text}");
}

/// An unreadable ledger writes nothing rather than risking a duplicate.
#[test]
fn record_once_skips_an_unreadable_ledger() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = savings_log_in(dir.path());
    // A directory at the ledger path cannot be read as text.
    std::fs::create_dir_all(&ledger).expect("mkdir");
    let row = read("r-1", "summary", 10, 4, DAY_1);
    assert_eq!(
        record_once(&ledger, &row).expect("io"),
        AppendOnce::LedgerUnreadable
    );
}

/// `row` as a line with its cost marked unknown (#11034).
fn unpriced(row: &SummarizerRow) -> String {
    let mut value = serde_json::to_value(row).expect("json");
    value["cost_saved_usd"] = serde_json::json!(0.0);
    value["cost_unknown"] = serde_json::json!(true);
    value.to_string()
}

/// #11034 AC4: an unpriced summarizer row keeps its signed tokens; the money
/// figure says it is incomplete, and never prints $0 when nothing was priced.
#[test]
fn unpriced_summarizer_rows_keep_tokens_and_never_read_as_zero_dollars() {
    let gain = unpriced(&read("u-gain", "summary", 1_000, 200, DAY_2));
    let loss = unpriced(&read("u-loss", "summary", 100, 300, DAY_2));
    let cost = unpriced(&build("sha256-u", SESSION, 300, 100, 0.0));
    let alone = fold_summarizer(&[gain.clone(), loss, cost].join("\n"), &window());
    let t = &alone.total;
    assert_eq!(
        (t.gain_tokens, t.loss_tokens, t.build_tokens, t.net_tokens),
        (800, 200, 400, 200)
    );
    assert_eq!(alone.skipped.total(), 0, "{:?}", alone.skipped);
    let json = serde_json::to_value(&alone).expect("json");
    assert_eq!(json["total"]["cost_unknown_rows"], 3, "{json}");
    let shown = render_text(&alone);
    assert!(shown.contains("cost unknown for 3 rows"), "{shown}");
    assert!(!shown.contains('$'), "{shown}");

    let mut lines = fixture_lines();
    lines.push(gain);
    let mixed = fold_summarizer(&lines.join("\n"), &window());
    assert!(close(mixed.total.net_usd, 0.0006), "the priced rows only");
    let shown = render_text(&mixed);
    assert!(
        shown.contains("net +1000 tok ($0.0006, incomplete: cost unknown for 1 row)"),
        "{shown}"
    );

    // A marked row that still states an amount contradicts itself.
    let broken = unpriced(&read("u-bad", "summary", 1_000, 200, DAY_2))
        .replace("\"cost_saved_usd\":0.0", "\"cost_saved_usd\":0.5");
    let report = fold_summarizer(&broken, &window());
    assert_eq!((report.total.rows(), report.skipped.invalid), (0, 1));
}
