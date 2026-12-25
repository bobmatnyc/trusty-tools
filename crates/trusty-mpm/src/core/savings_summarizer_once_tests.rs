//! Once-guard and reader-fixture tests for the summarizer rows (#13629).
//!
//! Why: the reader will call [`record_once`] on every read, so the guards must
//! hold exactly-once for the reader's real call pattern, under racing writers,
//! and without parsing the ledger on each write.
//! What: a simulated reader ([`Reader`]) drives the tm-side record API through
//! two sessions, a transport retry, a follow-up, an edit and a small doc; the
//! key-index tests cover the race, the error arms, the rebuild and the
//! structural "index, not ledger" property; one test measures write time on a
//! 100k-row ledger.
//! Test: this file.

use std::path::PathBuf;
use std::time::Instant;

use super::*;
use crate::core::savings::{TECHNIQUE_COMPRESS, TECHNIQUE_DIVERT, savings_log_in};
use crate::core::savings_status::{GroupBy, fold_status, render_text as status_text};

const A: &str = "sess-a";
const B: &str = "sess-b";
const RATE: f64 = 3.0; // USD per million input tokens
const DAY_1: &str = "2026-12-15";
const DAY_2: &str = "2026-12-16";

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-12
}

/// One document revision as the reader sees it; `version` is the opaque
/// `doc_version`, never a path, title or raw hash.
struct Doc {
    version: &'static str,
    full: u64,
}

const REV1: Doc = Doc {
    version: "v-doc1-r1",
    full: 2_000,
};
const REV2: Doc = Doc {
    version: "v-doc1-r2",
    full: 2_400,
};
/// At or under the size limit: never summarized, so no build row.
const SMALL: Doc = Doc {
    version: "v-doc2-r1",
    full: 120,
};

/// One model build: input and output tokens and its cost in USD.
type Build = (u64, u64, f64);

/// The simulated reader: the tm-side calls the real reader makes, in order.
struct Reader {
    ledger: PathBuf,
    requests: u32,
    day: &'static str,
}

impl Reader {
    fn new(root: &Path) -> Self {
        Reader {
            ledger: savings_log_in(root),
            requests: 0,
            day: DAY_1,
        }
    }

    /// THE one place a read request is keyed. A `read_id` is globally unique
    /// per read request: a transport retry reuses it, a follow-up mints a new
    /// one. If the reader changes how follow-up reads are keyed, edit here.
    fn new_request(&mut self, _session: &str) -> String {
        self.requests += 1;
        format!("rq-{}", self.requests)
    }

    fn stamp(&self, mut row: SummarizerRow) -> SummarizerRow {
        row.row.ts = format!("{}T10:{:02}:00Z", self.day, self.requests % 60);
        row
    }

    /// A summary build of `doc`, as the session that triggered it.
    fn build(&self, session: &str, doc: &Doc, (input, output, cost): Build) -> AppendOnce {
        let row = build_row(&BuildMeasure {
            session_id: session,
            doc_version: doc.version,
            input_tokens: input,
            output_tokens: output,
            cost_usd: cost,
            model_source: "",
            estimated: false,
        })
        .expect("a valid build row");
        record_once(&self.ledger, &self.stamp(row)).expect("io")
    }

    /// Emit one read row with an explicit `read_id` (a retry passes the old one).
    fn emit(
        &self,
        session: &str,
        read_id: &str,
        doc: &Doc,
        form: &str,
        full: u64,
        returned: u64,
    ) -> AppendOnce {
        let row = read_row(&ReadMeasure {
            session_id: session,
            read_id,
            doc_version: doc.version,
            form,
            full_tokens: full,
            returned_tokens: returned,
            input_per_million: RATE,
            model_source: "",
            estimated: false,
        })
        .expect("a valid read row");
        record_once(&self.ledger, &self.stamp(row)).expect("io")
    }

    /// A new read request of the whole document.
    fn open(
        &mut self,
        session: &str,
        doc: &Doc,
        form: &str,
        returned: u64,
    ) -> (String, AppendOnce) {
        let id = self.new_request(session);
        let outcome = self.emit(session, &id, doc, form, doc.full, returned);
        (id, outcome)
    }

    /// A follow-up (`read --lines`, `find`): a new request, `full_tokens = 0`.
    fn follow_up(&mut self, session: &str, doc: &Doc, returned: u64) -> AppendOnce {
        let id = self.new_request(session);
        self.emit(session, &id, doc, FORM_PASSAGE, 0, returned)
    }
}

/// Point 1: two sessions, a transport retry, a follow-up, an edit and a small
/// doc give 5 read rows, 2 build rows and the signed net, total and per day.
///
/// Day 1: build rev1 (1500 + 200 tok, $0.0060); A and B read rev1 at
/// 2000 -> 400 (+1600, $0.0048 each); A's follow-up returns 300 (-300,
/// -$0.0009); the small doc passes through (0). Net +1200 tok, $0.0027.
/// Day 2: build rev2 (1800 + 250 tok, $0.0070); A reads rev2 at 2400 -> 500
/// (+1900, $0.0057). Net -150 tok, -$0.0013, a loss.
/// Total: 5100 - 300 - 3750 = +1050 tok, $0.0014.
#[test]
fn reader_fixture_counts_each_read_and_build_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let r = record_fixture(dir.path());

    let text = std::fs::read_to_string(&r.ledger).expect("read");
    let rows: Vec<SummarizerRow> = summarizer_rows(&text).collect();
    let reads: Vec<&str> = rows
        .iter()
        .filter(|row| row.kind == SummarizerKind::Read)
        .map(|row| row.read_id.as_str())
        .collect();
    let mut unique = reads.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!((reads.len(), unique.len()), (5, 5), "{text}");
    let builds: Vec<&str> = rows
        .iter()
        .filter(|row| row.kind == SummarizerKind::Build)
        .map(|row| row.doc_version.as_str())
        .collect();
    assert_eq!(builds, vec![REV1.version, REV2.version], "{text}");
    let index = std::fs::read_to_string(keys::index_path(&r.ledger)).expect("index");
    assert_eq!(index.lines().count(), 7, "{index}");

    let today = chrono::NaiveDate::parse_from_str(DAY_2, "%Y-%m-%d").expect("date");
    let report = fold_status(dir.path(), GroupBy::Tool, 2, today);
    let rendered = status_text(&report);
    for want in [
        "summarizer (measured): gain +5100 tok, build -3750 tok, loss -300 tok, net +1050 tok ($0.0014)".to_string(),
        format!("  {DAY_2}  net -150 tok (-$0.0013), a loss  (reads 1, builds 1)"),
        format!("  {DAY_1}  net +1200 tok ($0.0027)  (reads 4, builds 1)"),
    ] {
        assert!(rendered.contains(&want), "missing {want:?} in:\n{rendered}");
    }
    let json = serde_json::to_value(&report).expect("to json");
    let s = &json["summarizer"];
    assert_eq!(s["total"]["net_tokens"], 1_050);
    assert_eq!(s["total"]["reads"], 5);
    assert_eq!(s["total"]["pass_through_reads"], 1);
    assert_eq!(s["total"]["builds"], 2);
    assert_eq!(s["total"]["loss_tokens"], 300);
    assert!(close(s["total"]["net_usd"].as_f64().expect("f64"), 0.0014));
    assert_eq!(s["days"][0]["day"], DAY_2);
    assert_eq!(s["days"][0]["net"]["net_tokens"], -150);
    assert!(close(
        s["days"][0]["net"]["net_usd"].as_f64().expect("f64"),
        -0.0013
    ));
    assert_eq!(s["days"][1]["net"]["net_tokens"], 1_200);
    assert!(close(
        s["days"][1]["net"]["net_usd"].as_f64().expect("f64"),
        0.0027
    ));
    // #13629 coverage: JSON always carries the skips; text only when any.
    assert_eq!(
        s["skipped"],
        serde_json::json!({"malformed": 0, "invalid": 0, "duplicate": 0})
    );
    assert!(!rendered.contains("summarizer coverage"), "{rendered}");
}

/// #13629 coverage: the reader fixture plus one truncated summarizer line, one
/// build row whose signs contradict its kind and one crash duplicate of a
/// read. Every summarizer line on the ledger is either counted or skipped
/// with its reason, the net stays +1050 tok / $0.0014, and the coverage line
/// stays apart from the opportunity dry-run drop marker.
#[test]
fn reader_fixture_reports_each_skipped_summarizer_line() {
    use std::io::Write as _;
    let dir = tempfile::tempdir().expect("temp dir");
    let r = record_fixture(dir.path());
    let text = std::fs::read_to_string(&r.ledger).expect("read");
    let rows: Vec<SummarizerRow> = summarizer_rows(&text).collect();
    let first = rows
        .iter()
        .find(|row| row.kind == SummarizerKind::Read && row.read_id == "rq-1")
        .expect("the first read");

    // A crash duplicate of rq-1, later the same day.
    let mut duplicate = first.clone();
    duplicate.row.ts = format!("{DAY_1}T23:59:00Z");
    append_row(&r.ledger, &duplicate).expect("append the duplicate");
    // A build that claims a gain: its signs contradict its kind.
    let mut contradicting = rows
        .iter()
        .find(|row| row.kind == SummarizerKind::Build)
        .expect("a build")
        .clone();
    contradicting.doc_version = "v-doc9-r1".to_string();
    contradicting.row.tokens_saved = 900;
    contradicting.row.cost_saved_usd = 0.0027;
    append_row(&r.ledger, &contradicting).expect("append the contradicting row");
    // A line cut short by a crash mid-write.
    let full = serde_json::to_string(first).expect("serialise");
    let cut = &full[..full.find("\"tokens_saved\"").expect("tokens_saved field")];
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&r.ledger)
        .expect("open ledger");
    writeln!(file, "{cut}").expect("append the malformed line");
    drop(file);
    // The opportunity cap marker for DAY_2: 4 opportunity rows dropped.
    let opp = crate::core::savings_opportunity::opportunity_dir_in(dir.path());
    std::fs::create_dir_all(&opp).expect("mkdir");
    std::fs::write(opp.join(format!("{DAY_2}.dropped")), "....").expect("marker");

    let text = std::fs::read_to_string(&r.ledger).expect("read");
    let lines = text
        .lines()
        .filter(|l| l.contains("\"technique\":\"summarizer\""))
        .count();
    let today = chrono::NaiveDate::parse_from_str(DAY_2, "%Y-%m-%d").expect("date");
    let report = fold_status(dir.path(), GroupBy::Tool, 2, today);
    let s = &report.summarizer;
    let skipped = s.skipped.malformed + s.skipped.invalid + s.skipped.duplicate;
    assert_eq!(lines, 10, "{text}");
    assert_eq!(s.total.rows() + skipped, lines as u64, "counted + skipped");
    assert_eq!(
        (s.skipped.malformed, s.skipped.invalid, s.skipped.duplicate),
        (1, 1, 1)
    );
    assert_eq!((s.total.reads, s.total.builds), (5, 2));
    assert_eq!(s.total.net_tokens, 1_050);
    assert!(close(s.total.net_usd, 0.0014));

    let rendered = status_text(&report);
    let want =
        "summarizer coverage: 7 rows counted, 3 skipped (malformed 1, invalid 1, duplicate 1)";
    let coverage: Vec<&str> = rendered.lines().filter(|l| l.contains(want)).collect();
    assert_eq!(coverage.len(), 1, "{rendered}");
    assert!(!coverage[0].contains("dry-run rows dropped"), "{rendered}");
    // The opportunity marker renders once, on its own line.
    let day_2 = report.days.first().expect("day 2");
    assert_eq!((day_2.undercounted, day_2.dropped_rows), (true, 4));
    let marker =
        "  opportunity ledger: 4 dry-run rows dropped (day cap); savings totals are not affected";
    assert_eq!(
        rendered.lines().filter(|l| *l == marker).count(),
        1,
        "{rendered}"
    );
    assert_eq!(
        rendered.matches("dry-run rows dropped").count(),
        1,
        "{rendered}"
    );

    let json = serde_json::to_value(&report).expect("to json");
    let j = &json["summarizer"]["skipped"];
    assert_eq!(
        (&j["malformed"], &j["invalid"], &j["duplicate"]),
        (
            &serde_json::json!(1),
            &serde_json::json!(1),
            &serde_json::json!(1)
        )
    );
}

/// The reader fixture's calls on a fresh ledger under `root`, each outcome
/// asserted; shared by [`reader_fixture_counts_each_read_and_build_once`] and
/// [`a_row_duplicated_by_a_crash_before_its_key_leaves_the_net_unchanged`].
fn record_fixture(root: &Path) -> Reader {
    use crate::core::savings::AppendOnce::{AlreadyPresent, Appended};
    let mut r = Reader::new(root);

    assert_eq!(r.build(A, &REV1, (1_500, 200, 0.0060)), Appended);
    let (a_rev1, first) = r.open(A, &REV1, FORM_SUMMARY, 400);
    assert_eq!(first, Appended);
    // (a) transport retry: same request, same read_id, written once.
    assert_eq!(
        r.emit(A, &a_rev1, &REV1, FORM_SUMMARY, REV1.full, 400),
        AlreadyPresent
    );
    // B also triggers a build of rev1: the guard is keyed on doc_version only.
    assert_eq!(r.build(B, &REV1, (1_600, 210, 0.0064)), AlreadyPresent);
    assert_eq!(r.open(B, &REV1, FORM_SUMMARY, 400).1, Appended);
    // (b) follow-up: a new request with its own read_id, a negative row.
    assert_eq!(r.follow_up(A, &REV1, 300), Appended);
    assert_eq!(r.open(A, &SMALL, FORM_FULL, SMALL.full).1, Appended);
    r.day = DAY_2;
    assert_eq!(r.build(A, &REV2, (1_800, 250, 0.0070)), Appended);
    assert_eq!(r.open(A, &REV2, FORM_SUMMARY, 500).1, Appended);
    r
}

/// #13629: a crash after a row and before its key leaves the row with no key,
/// so the retry writes it again. A duplicate read row and a duplicate build
/// row, stamped later the same day, must leave every summarizer figure as it
/// was: the fold counts each `read_id` and each build `doc_version` once.
#[test]
fn a_row_duplicated_by_a_crash_before_its_key_leaves_the_net_unchanged() {
    let dir = tempfile::tempdir().expect("temp dir");
    let r = record_fixture(dir.path());
    let today = chrono::NaiveDate::parse_from_str(DAY_2, "%Y-%m-%d").expect("date");
    let before = fold_status(dir.path(), GroupBy::Tool, 2, today).summarizer;
    assert_eq!(before.total.net_tokens, 1_050);

    let text = std::fs::read_to_string(&r.ledger).expect("read");
    let rows: Vec<SummarizerRow> = summarizer_rows(&text).collect();
    let read = rows
        .iter()
        .find(|row| row.kind == SummarizerKind::Read && row.read_id == "rq-1")
        .expect("the first read");
    let build = rows
        .iter()
        .find(|row| row.kind == SummarizerKind::Build && row.doc_version == REV2.version)
        .expect("the rev2 build");
    for row in [read, build] {
        let mut retry = row.clone();
        retry.row.ts = format!("{}T23:59:00Z", &row.row.ts[..10]);
        append_row(&r.ledger, &retry).expect("append the duplicate");
    }

    let after = fold_status(dir.path(), GroupBy::Tool, 2, today).summarizer;
    // #13629: the figures stand; the two duplicates show as skipped.
    assert_eq!((&after.total, &after.days), (&before.total, &before.days));
    assert_eq!(after.skipped.duplicate, 2);
    assert_eq!((after.total.reads, after.total.builds), (5, 2));
    assert!(close(after.total.net_usd, 0.0014));
}

/// The reader's five forms make rows; `not_ready` and `outline` count
/// `full - returned`; `reader_unavailable` makes none.
#[test]
fn read_forms_are_the_readers_five_and_nothing_else() {
    let measure = |form: &'static str| ReadMeasure {
        session_id: A,
        read_id: "rq-forms",
        doc_version: REV1.version,
        form,
        full_tokens: 2_000,
        returned_tokens: 150,
        input_per_million: RATE,
        model_source: "",
        estimated: false,
    };
    for form in READ_FORMS {
        let row = read_row(&measure(form)).expect("a reader form");
        assert_eq!(row.row.tokens_saved, 1_850, "{form}");
        assert_eq!(row.form, form);
    }
    assert_eq!(
        read_row(&measure("reader_unavailable")).expect_err("no row"),
        SummarizerRowError::UnknownForm
    );
}

fn read_with_id(read_id: &str) -> SummarizerRow {
    read_row(&ReadMeasure {
        session_id: A,
        read_id,
        doc_version: REV1.version,
        form: FORM_SUMMARY,
        full_tokens: 1_000,
        returned_tokens: 200,
        input_per_million: RATE,
        model_source: "",
        estimated: false,
    })
    .expect("a valid read row")
}

fn line(row: &impl serde::Serialize) -> String {
    serde_json::to_string(row).expect("serialise")
}

fn ledger_in(dir: &tempfile::TempDir) -> PathBuf {
    let ledger = savings_log_in(dir.path());
    std::fs::create_dir_all(ledger.parent().expect("parent")).expect("mkdir");
    ledger
}

/// Point 2: 16 racing writers of one `read_id` leave one row and one key.
#[test]
fn racing_writers_record_one_read_id_once() {
    for attempt in 0..5 {
        let dir = tempfile::tempdir().expect("temp dir");
        let ledger = ledger_in(&dir);
        let row = read_with_id("rq-race");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let (ledger, row) = (ledger.clone(), row.clone());
                let barrier = std::sync::Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    record_once(&ledger, &row).expect("record")
                })
            })
            .collect();
        let appended = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .filter(|outcome| *outcome == AppendOnce::Appended)
            .count();
        assert_eq!(appended, 1, "attempt {attempt}");
        let text = std::fs::read_to_string(&ledger).expect("read");
        assert_eq!(text.lines().count(), 1, "attempt {attempt}:\n{text}");
        let index = std::fs::read_to_string(keys::index_path(&ledger)).expect("index");
        assert_eq!(index, "read rq-race\n", "attempt {attempt}");
    }
}

/// Point 2, error arm (Fail-Open Check): an unreadable key index writes
/// nothing, rather than letting a duplicate through.
#[test]
fn record_once_skips_an_unreadable_key_index() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ledger_in(&dir);
    // A directory at the index path cannot be read as text.
    std::fs::create_dir_all(keys::index_path(&ledger)).expect("mkdir");
    assert_eq!(
        record_once(&ledger, &read_with_id("rq-1")).expect("io"),
        AppendOnce::LedgerUnreadable
    );
    assert!(!ledger.exists(), "no row may be written");
}

/// #13629, fail-closed: when the row cannot be appended, no key is written and
/// the error propagates, so a retry records the row once.
#[test]
fn a_failed_row_append_writes_no_key_and_a_retry_records_the_row() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ledger_in(&dir);
    let index = keys::index_path(&ledger);
    // The index exists, so the guard never reads the ledger; a directory at
    // the ledger path then makes `append_row` fail.
    std::fs::write(&index, "").expect("index");
    std::fs::create_dir(&ledger).expect("mkdir");
    let row = read_with_id("rq-1");
    record_once(&ledger, &row).expect_err("append_row must fail");
    assert_eq!(
        std::fs::read_to_string(&index).expect("index"),
        "",
        "a key was written for a row that was not"
    );

    std::fs::remove_dir(&ledger).expect("rmdir");
    assert_eq!(
        record_once(&ledger, &row).expect("io"),
        AppendOnce::Appended
    );
    let text = std::fs::read_to_string(&ledger).expect("read");
    assert_eq!(text.lines().count(), 1, "{text}");
    assert_eq!(
        std::fs::read_to_string(&index).expect("index"),
        "read rq-1\n"
    );
}

/// Point 2: a key the line-per-key index cannot hold is refused before any
/// write.
#[test]
fn record_once_refuses_a_key_it_cannot_index() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ledger_in(&dir);
    let mut row = read_with_id("rq-1");
    row.read_id = "rq 1\nbuild v-x".to_string();
    let err = record_once(&ledger, &row).expect_err("must refuse");
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    assert!(!ledger.exists() && !keys::index_path(&ledger).exists());
}

/// Point 2: a ledger with summarizer rows and no index (written before the
/// index existed, or the index removed) is indexed once, so its rows still
/// guard.
#[test]
fn a_missing_key_index_is_rebuilt_from_the_ledger_once() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ledger_in(&dir);
    append_row(&ledger, &read_with_id("rq-old")).expect("append");
    assert_eq!(
        record_once(&ledger, &read_with_id("rq-old")).expect("io"),
        AppendOnce::AlreadyPresent
    );
    let index = std::fs::read_to_string(keys::index_path(&ledger)).expect("index");
    assert_eq!(index, "read rq-old\n");
}

/// Point 2, structural: once the index exists a write decides from it alone.
/// A summarizer row planted in the ledger behind the index's back would be a
/// duplicate to a ledger scan; the write appends it, so it did not scan.
#[test]
fn a_write_consults_the_key_index_not_the_ledger() {
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ledger_in(&dir);
    assert_eq!(
        record_once(&ledger, &read_with_id("rq-1")).expect("io"),
        AppendOnce::Appended
    );
    append_row(&ledger, &read_with_id("rq-planted")).expect("plant");
    assert_eq!(
        record_once(&ledger, &read_with_id("rq-planted")).expect("io"),
        AppendOnce::Appended,
        "the write read the ledger"
    );
}

/// Point 3: write time on a 100k-row mixed ledger, printed per write, plus
/// the structural property of [`a_write_consults_the_key_index_not_the_ledger`]
/// at that size. No wall-clock assertion.
#[test]
fn large_ledger_write_reads_only_the_key_index() {
    const ROWS: usize = 100_000;
    const SUMMARIZER_EVERY: usize = 10; // 10k summarizer rows
    const WRITES: usize = 200;
    let dir = tempfile::tempdir().expect("temp dir");
    let ledger = ledger_in(&dir);
    let other = |technique: &str| {
        line(&SavingsRow {
            ts: format!("{DAY_1}T09:00:00Z"),
            session_id: A.to_string(),
            technique: technique.to_string(),
            tokens_saved: 1_200,
            tokens_before: 2_400,
            cost_saved_usd: 0.0036,
            basis: format!("fixture {technique}"),
            model_source: String::new(),
            ..SavingsRow::default()
        })
    };
    let (divert, compress) = (other(TECHNIQUE_DIVERT), other(TECHNIQUE_COMPRESS));
    let template = line(&read_with_id("rq-TEMPLATE"));
    let mut text = String::with_capacity(ROWS * 260);
    for i in 0..ROWS {
        let row = match i % SUMMARIZER_EVERY {
            0 => template.replace("rq-TEMPLATE", &format!("rq-old-{i}")),
            n if n % 2 == 0 => divert.clone(),
            _ => compress.clone(),
        };
        text.push_str(&row);
        text.push('\n');
    }
    std::fs::write(&ledger, &text).expect("write ledger");
    let ledger_bytes = text.len();

    let started = Instant::now();
    assert_eq!(
        record_once(&ledger, &read_with_id("rq-old-0")).expect("io"),
        AppendOnce::AlreadyPresent,
        "the one-time rebuild indexes the old rows"
    );
    let rebuild = started.elapsed();
    append_row(&ledger, &read_with_id("rq-planted")).expect("plant");

    let started = Instant::now();
    for i in 0..WRITES {
        let outcome = record_once(&ledger, &read_with_id(&format!("rq-new-{i}"))).expect("io");
        assert_eq!(outcome, AppendOnce::Appended);
    }
    let per_write = started.elapsed() / WRITES as u32;
    let index_bytes = std::fs::metadata(keys::index_path(&ledger))
        .expect("index")
        .len();
    println!(
        "large ledger: {ROWS} rows ({ledger_bytes} bytes), index {index_bytes} bytes; \
         one-time rebuild {rebuild:?}; {WRITES} writes at {per_write:?} per write"
    );

    assert_eq!(
        record_once(&ledger, &read_with_id("rq-planted")).expect("io"),
        AppendOnce::Appended,
        "a write read the ledger instead of the key index"
    );
    let keys_written = ROWS / SUMMARIZER_EVERY + WRITES + 1;
    let index = std::fs::read_to_string(keys::index_path(&ledger)).expect("index");
    assert_eq!(index.lines().count(), keys_written);
    assert!(
        (index_bytes as usize) * 10 < ledger_bytes,
        "the index must stay small"
    );
}
