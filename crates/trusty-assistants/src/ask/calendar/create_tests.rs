//! The verified own-calendar create, its record and the retry rule (#13784).
//!
//! Why: each test drives the real tool over a calendar that keeps what it is
//! sent, so a second event, or a claim the calendar does not back, shows up
//! as a stored event or a sent request. Time is a clock the test sets; nothing
//! waits. Synthetic titles only.
//! Test: this module IS the test.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::{Value, json};
use trusty_code::tools::{ToolExecutor, ToolResult};

use super::CalendarTool;
use super::create::{CreateGate, UnixClock, is_unknown, settle_secs};
use super::create_book::{
    Attempt, Book, CREATE_RECORD_VERSION, CreateRecord, End, KEEP_FINISHED, MAX_LINES, Wanted,
    fold, kept,
};
use crate::ask::gw_backend::tests::{
    ALPHA_ACCOUNT, Faults, FixedProbe, LoopbackCalendar, StoringCalendar, alpha_home, alpha_row,
    stored_event,
};
use crate::ask::gw_backend::{AccountSource, BackendError, CalendarBackend};
use crate::assistants::AssistantHome;
use crate::channels::accounts::ConfigAccountBinding;

/// The fixtures' first "now".
const START: i64 = 1_800_000_000;
/// The settle window under the default ask timeout.
const WINDOW: i64 = 900;
const TITLE: &str = "Synthetic sync";

struct SetClock(AtomicI64);

impl UnixClock for SetClock {
    fn now(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// One assistant home, one calendar and one clock, shared by every tool made.
struct Rig {
    dir: tempfile::TempDir,
    home: AssistantHome,
    calendar: Arc<StoringCalendar>,
    clock: Arc<SetClock>,
}

impl Rig {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = alpha_home(dir.path(), &alpha_row(""));
        Self {
            dir,
            home,
            calendar: Arc::new(StoringCalendar::default()),
            clock: Arc::new(SetClock(AtomicI64::new(START))),
        }
    }

    /// Rewrite the home's `config.toml`.
    fn configure(&self, config: &str) {
        alpha_home(self.dir.path(), config);
    }

    /// A new tool instance, as a restarted daemon or a `ta approve` makes.
    fn tool(&self) -> CalendarTool {
        self.tool_on(self.calendar.clone())
    }

    /// [`Self::tool`] over another backend.
    fn tool_on(&self, backend: Arc<dyn CalendarBackend>) -> CalendarTool {
        let probe = Arc::new(FixedProbe(Ok(true)));
        let binding = ConfigAccountBinding::with_probe(&self.home, probe);
        CalendarTool::new(
            AccountSource::new(binding),
            backend,
            CreateGate::with_clock(&self.home, self.clock.clone()),
        )
    }

    /// Create `title` with a new tool instance.
    async fn create(&self, title: &str) -> ToolResult {
        self.tool().execute(args(title)).await
    }

    fn at(&self, secs: i64) {
        self.clock.0.store(START + secs, Ordering::SeqCst);
    }

    fn sends(&self) -> usize {
        self.calendar.creates().len()
    }

    /// The event id of the `n`th create sent.
    fn sent_id(&self, n: usize) -> String {
        let id = self.calendar.creates()[n]["event"]["id"].clone();
        id.as_str().expect("the request carries an id").to_string()
    }

    fn record(&self) -> String {
        std::fs::read_to_string(Book::path_for(&self.home)).expect("record file")
    }

    /// Make the next create unknown: the request never arrives.
    fn lose_request(&self) {
        self.calendar.fail(Faults {
            refuse_create: Some(BackendError::Request),
            ..Faults::default()
        });
    }

    /// Make the next create unknown: it is stored, and nothing can be read.
    fn lose_answer_and_reads(&self) {
        self.calendar.fail(Faults {
            lose_answer: true,
            fail_reads: Some(BackendError::Request),
            ..Faults::default()
        });
    }

    fn heal(&self) {
        self.calendar.fail(Faults::default());
    }
}

fn args(title: &str) -> Value {
    json!({"action": "create", "summary": title,
           "start": "2026-12-07T10:00:00+01:00", "end": "2026-12-07T10:30:00+01:00"})
}

/// The `create_event` fields the tool builds from [`args`].
fn fields(title: &str) -> Value {
    json!({"event": {"summary": title},
           "start_time": "2026-12-07T10:00:00+01:00", "end_time": "2026-12-07T10:30:00+01:00"})
}

/// An attempt at `fields(title)` recorded at [`START`], as a create makes it.
fn attempt(event_id: &str, title: &str) -> Attempt {
    let wanted = Wanted::of(&fields(title)).expect("wanted");
    Attempt {
        v: CREATE_RECORD_VERSION,
        attempt: format!("try-{event_id}"),
        event_id: event_id.to_string(),
        at: START,
        settle_after: START + WINDOW,
        account: ALPHA_ACCOUNT.to_string(),
        calendar: "primary".to_string(),
        request_sha256: wanted.request_sha256,
        title_sha256: wanted.title_sha256,
        start: wanted.start,
        end: wanted.end,
    }
}

fn settled(attempt: &Attempt, end: End) -> CreateRecord {
    CreateRecord::Settled {
        v: CREATE_RECORD_VERSION,
        event_id: attempt.event_id.clone(),
        attempt: attempt.attempt.clone(),
        at: START,
        end,
    }
}

fn body(result: &ToolResult) -> Value {
    serde_json::from_str(result.content()).expect("json result")
}

/// Assert the `status` and `written` of an error result; returns its body.
#[track_caller]
fn refused(result: &ToolResult, status: &str, written: Value) -> Value {
    assert!(result.is_error(), "{result:?}");
    let body = body(result);
    assert_eq!(body["status"], status, "{body}");
    assert_eq!(body["written"], written, "{body}");
    // Event text stays out of an error, which other layers may log.
    assert!(!result.content().contains("Synthetic"), "{body}");
    body
}

#[track_caller]
fn done(result: &ToolResult, status: &str) -> Value {
    assert!(!result.is_error(), "{result:?}");
    let body = body(result);
    assert_eq!(body["status"], status, "{body}");
    assert_eq!(body["verified"], true, "{body}");
    body
}

/// Points 1 and 2: verified only from a read-back of the id that was sent;
/// not written only on a proven refusal; everything else unknown.
#[tokio::test]
async fn each_outcome_is_distinct_in_the_tool_result() {
    let rig = Rig::new();
    let out = done(&rig.create(TITLE).await, "created_verified");
    let id = rig.sent_id(0);
    assert_eq!(out["receipt"]["event_id"], id.as_str());
    assert!(id.len() >= 5 && id.chars().all(|c| matches!(c, '0'..='9' | 'a'..='v')));
    let reads = rig.calendar.of("get");
    assert_eq!(reads.len(), 1);
    assert_eq!(reads[0].event_id.as_deref(), Some(id.as_str()));

    // The answer is lost, the read-back is not: the event is there.
    let rig = Rig::new();
    rig.calendar.fail(Faults {
        lose_answer: true,
        ..Faults::default()
    });
    done(&rig.create(TITLE).await, "created_verified");

    for refusal in [
        BackendError::Rejected(403),
        BackendError::Rejected(404),
        BackendError::Client,
    ] {
        let rig = Rig::new();
        rig.calendar.fail(Faults {
            refuse_create: Some(refusal.clone()),
            ..Faults::default()
        });
        let out = rig.create(TITLE).await;
        let text = refused(&out, "not_written", json!(false));
        assert_eq!(text["cause"], refusal.to_string());
        assert!(!is_unknown(&out));
        // Proven, so it does not hold the calendar.
        rig.heal();
        done(&rig.create("Synthetic other").await, "created_verified");
    }

    let unknown = [
        // A timeout, a lost answer or a 5xx, and no event to read.
        Faults {
            refuse_create: Some(BackendError::Request),
            ..Faults::default()
        },
        // An unreadable answer.
        Faults {
            refuse_create: Some(BackendError::Unexpected),
            ..Faults::default()
        },
        // Accepted, but the read-back failed.
        Faults {
            fail_reads: Some(BackendError::Request),
            ..Faults::default()
        },
    ];
    for faults in unknown {
        let rig = Rig::new();
        rig.calendar.fail(faults.clone());
        let out = rig.create(TITLE).await;
        let text = refused(&out, "outcome_unknown", json!("unknown"));
        assert_eq!(text["event_id"], rig.sent_id(0).as_str(), "{faults:?}");
        assert!(is_unknown(&out));
    }
}

/// Point 2, through the real Google client: a status that proves nothing was
/// stored is "not written" and the next create is sent; any other status, and
/// an answer that is no event, stays unknown and holds the calendar.
#[tokio::test]
async fn a_refused_create_does_not_hold_the_calendar() {
    const BODY: &str = "Synthetic refusal naming google api error 400";
    for (first, proven) in [
        ((400, BODY), true),
        ((403, BODY), true),
        ((404, BODY), true),
        ((429, BODY), true),
        ((408, BODY), false),
        ((409, BODY), false),
        ((500, BODY), false),
        ((503, BODY), false),
        ((200, "Synthetic text"), false),
        ((200, "{\"error\": \"Synthetic\"}"), false),
    ] {
        let rig = Rig::new();
        let answers = vec![first, (200, "{}")];
        let google = LoopbackCalendar::answering(rig.calendar.clone(), answers).await;
        let google = Arc::new(google);
        let out = rig.tool_on(google.clone()).execute(args(TITLE)).await;
        let other = args("Synthetic other");
        let next = rig.tool_on(google.clone()).execute(other).await;
        let hits = google.hits.load(Ordering::SeqCst);
        if proven {
            let text = refused(&out, "not_written", json!(false));
            let cause = text["cause"].as_str().expect("cause");
            assert!(cause.contains(&format!("HTTP {}", first.0)), "{cause}");
            done(&next, "created_verified");
            assert_eq!(hits, 2, "{first:?}");
        } else {
            refused(&out, "outcome_unknown", json!("unknown"));
            refused(&next, "blocked_by_unknown_create", json!(false));
            assert_eq!(hits, 1, "{first:?}");
        }
    }
}

/// Point 2: a read-back with another title or time, or a cancelled event, is
/// never success.
#[tokio::test]
async fn a_read_back_that_differs_is_not_success() {
    let other = json!({"dateTime": "2026-12-07T15:00:00+01:00"});
    for (key, value, named) in [
        ("summary", json!("Synthetic changed"), "title"),
        ("start", other.clone(), "start"),
        ("end", other, "end"),
        ("status", json!("cancelled"), "cancelled"),
        ("id", json!("evtother"), "could not be read back"),
    ] {
        let rig = Rig::new();
        rig.calendar.fail(Faults {
            tamper: Some((key, value)),
            ..Faults::default()
        });
        let out = rig.create(TITLE).await;
        let text = refused(&out, "outcome_unknown", json!("unknown"));
        let cause = text["cause"].as_str().expect("cause");
        assert!(cause.contains(named), "{key}: {cause}");
    }
    // The same instant written in another offset is no difference.
    let rig = Rig::new();
    rig.calendar.fail(Faults {
        tamper: Some(("start", json!({"dateTime": "2026-12-07T09:00:00Z"}))),
        ..Faults::default()
    });
    done(&rig.create(TITLE).await, "created_verified");
}

/// Points 3 and 4: a lost answer, then the same request from another tool
/// instance over the same home, finds the one event and sends nothing.
#[tokio::test]
async fn a_lost_answer_then_a_retry_finds_one_event() {
    let rig = Rig::new();
    rig.lose_answer_and_reads();
    refused(
        &rig.create(TITLE).await,
        "outcome_unknown",
        json!("unknown"),
    );
    rig.heal();
    let out = done(&rig.create(TITLE).await, "already_present");
    assert_eq!(out["receipt"]["event_id"], rig.sent_id(0).as_str());
    assert_eq!(rig.sends(), 1);
    assert_eq!(rig.calendar.stored().len(), 1);
    assert!(!rig.record().contains("Synthetic"), "{}", rig.record());

    // Settled: the same request again is a new event with a new id.
    done(&rig.create(TITLE).await, "created_verified");
    assert_ne!(rig.sent_id(0), rig.sent_id(1));
}

/// Point 4: while the earlier create cannot be read, a changed title sends
/// nothing; once it can, the earlier event is reported and still nothing is
/// sent by that call.
#[tokio::test]
async fn a_failed_read_then_a_changed_title_sends_nothing() {
    let rig = Rig::new();
    rig.lose_answer_and_reads();
    rig.create(TITLE).await;
    let blocked = rig.create("Synthetic renamed").await;
    let text = refused(&blocked, "blocked_by_unknown_create", json!(false));
    assert_eq!(text["earlier"]["event_id"], rig.sent_id(0).as_str());
    assert_eq!(text["earlier"]["written"], "unknown");

    rig.heal();
    let found = rig.create("Synthetic renamed").await;
    let text = refused(&found, "earlier_create_found", json!(false));
    assert_eq!(text["receipt"]["event_id"], rig.sent_id(0).as_str());
    assert_eq!(rig.sends(), 1);
    assert_eq!(rig.calendar.stored().len(), 1);

    done(&rig.create("Synthetic renamed").await, "created_verified");
    assert_eq!(rig.sends(), 2);
}

/// Point 4: an absent read one second before the window ends refuses the same
/// and another request; at its end it releases both, the same request with
/// the recorded id.
#[tokio::test]
async fn an_absent_read_inside_the_window_refuses_and_one_after_it_releases() {
    for title in [TITLE, "Synthetic other"] {
        let rig = Rig::new();
        rig.lose_request();
        rig.create(TITLE).await;
        rig.heal();
        rig.at(WINDOW - 1);
        let early = rig.create(title).await;
        if title == TITLE {
            refused(&early, "outcome_unknown", json!("unknown"));
        } else {
            refused(&early, "blocked_by_unknown_create", json!(false));
        }
        assert_eq!(rig.sends(), 1);

        rig.at(WINDOW);
        done(&rig.create(title).await, "created_verified");
        assert_eq!(rig.sends(), 2);
        assert_eq!(rig.sent_id(0) == rig.sent_id(1), title == TITLE);
    }
}

/// Point 4, the ruling: no amount of time releases the calendar while the
/// read by the event id fails.
#[tokio::test]
async fn time_passing_without_a_read_never_releases() {
    let rig = Rig::new();
    rig.lose_answer_and_reads();
    rig.create(TITLE).await;
    for secs in [WINDOW, 10 * WINDOW, 10 * 365 * 24 * 3600] {
        rig.at(secs);
        refused(
            &rig.create("Synthetic other").await,
            "blocked_by_unknown_create",
            json!(false),
        );
        refused(
            &rig.create(TITLE).await,
            "outcome_unknown",
            json!("unknown"),
        );
    }
    assert_eq!(rig.sends(), 1);
}

/// Point 4: a 404 from a calendar the account cannot see is no proof that the
/// event is absent. Nothing is sent until access is back and the event is
/// found; the same account or a rebound one.
#[tokio::test]
async fn an_unreachable_calendar_is_never_read_as_absent() {
    let config = alpha_row("calendar = \"one@example.com\"\n");
    for (account, free_busy) in [
        (ALPHA_ACCOUNT, false),
        ("beta-cal", false),
        ("beta-cal", true),
    ] {
        let rig = Rig::new();
        rig.configure(&config);
        rig.lose_answer_and_reads();
        rig.create(TITLE).await;
        assert_eq!(rig.calendar.stored().len(), 1);

        rig.configure(&config.replace(ALPHA_ACCOUNT, account));
        rig.calendar.fail(Faults {
            no_access: (!free_busy).then_some(account),
            free_busy,
            ..Faults::default()
        });
        rig.at(WINDOW);
        refused(
            &rig.create("Synthetic renamed").await,
            "blocked_by_unknown_create",
            json!(false),
        );
        refused(
            &rig.create(TITLE).await,
            "outcome_unknown",
            json!("unknown"),
        );

        rig.heal();
        let found = rig.create("Synthetic renamed").await;
        refused(&found, "earlier_create_found", json!(false));
        assert_eq!(rig.sends(), 1, "{account}");
        assert_eq!(rig.calendar.stored().len(), 1, "{account}");
    }
}

/// Point 4: access that comes back right after the first 404. The event is
/// found though a listing over its requested times leaves it out (moved,
/// cancelled); one the listing does hold is not absent either.
#[tokio::test]
async fn an_event_a_listing_leaves_out_is_still_found() {
    let moved = json!({"dateTime": "2026-12-07T15:00:00+01:00"});
    for (tamper, status) in [
        (Some(("start", moved)), "earlier_create_found"),
        (Some(("status", json!("cancelled"))), "earlier_create_found"),
        (None, "blocked_by_unknown_create"),
    ] {
        let rig = Rig::new();
        rig.calendar.fail(Faults {
            lose_answer: true,
            fail_reads: Some(BackendError::Request),
            tamper: tamper.clone(),
            ..Faults::default()
        });
        rig.create(TITLE).await;
        rig.calendar.fail(Faults {
            blind_reads: 1,
            ..Faults::default()
        });
        rig.at(WINDOW);
        let out = rig.create("Synthetic other").await;
        refused(&out, status, json!(false));
        assert_eq!(rig.sends(), 1, "{tamper:?}");
    }
}

/// Point 4: a resend refused because access was just lost proves nothing
/// about the first send, so the calendar stays held.
#[tokio::test]
async fn a_refused_resend_without_access_stays_unknown() {
    let rig = Rig::new();
    rig.lose_request();
    rig.create(TITLE).await;
    rig.at(WINDOW);
    rig.calendar.fail(Faults {
        revoke_on_create: true,
        ..Faults::default()
    });
    refused(
        &rig.create(TITLE).await,
        "outcome_unknown",
        json!("unknown"),
    );
    assert_eq!(rig.sends(), 2);
    rig.heal();
    refused(
        &rig.create("Synthetic other").await,
        "blocked_by_unknown_create",
        json!(false),
    );
    assert_eq!(rig.sends(), 2);
}

/// Point 4: the first send lands only after its id was released and another
/// event was created; a retry still finds it, and after a resend Google
/// refuses the id it already holds. One event for the request either way.
#[tokio::test]
async fn a_late_landing_after_the_release_makes_no_second_event() {
    let rig = Rig::new();
    rig.lose_request();
    rig.create(TITLE).await;
    rig.heal();
    rig.at(WINDOW);
    done(&rig.create("Synthetic other").await, "created_verified");
    rig.calendar
        .land("primary", stored_event(&rig.calendar.creates()[0]));
    done(&rig.create(TITLE).await, "already_present");
    assert_eq!(rig.sends(), 2);
    assert_eq!(rig.calendar.stored().len(), 2);

    // The resend is refused: proven not written by this call, but the id is
    // kept, so the first send landing now is still found.
    let rig = Rig::new();
    rig.lose_request();
    rig.create(TITLE).await;
    rig.at(WINDOW);
    rig.calendar.fail(Faults {
        refuse_create: Some(BackendError::Rejected(403)),
        ..Faults::default()
    });
    refused(&rig.create(TITLE).await, "not_written", json!(false));
    rig.heal();
    rig.calendar
        .land("primary", stored_event(&rig.calendar.creates()[0]));
    rig.at(2 * WINDOW);
    done(&rig.create(TITLE).await, "already_present");
    assert_eq!(rig.calendar.stored().len(), 1);
}

/// Point 4: an event that landed and was then deleted holds the calendar
/// until the window ends, is then reported, and its spent id is not reused.
#[tokio::test]
async fn a_deleted_event_is_reported_and_its_id_is_not_reused() {
    let rig = Rig::new();
    rig.calendar.fail(Faults {
        tamper: Some(("status", json!("cancelled"))),
        ..Faults::default()
    });
    refused(
        &rig.create(TITLE).await,
        "outcome_unknown",
        json!("unknown"),
    );
    rig.heal();
    refused(
        &rig.create(TITLE).await,
        "outcome_unknown",
        json!("unknown"),
    );
    rig.at(WINDOW);
    let found = rig.create(TITLE).await;
    let text = refused(&found, "earlier_create_found", json!(false));
    assert_eq!(text["differences"], json!(["cancelled"]));
    assert_eq!(rig.sends(), 1);
    done(&rig.create(TITLE).await, "created_verified");
    assert_ne!(rig.sent_id(0), rig.sent_id(1));
}

/// Point 3: a crash after the record and before the send leaves the attempt
/// unresolved: refused inside the window, then sent with the recorded id.
#[tokio::test]
async fn a_crash_between_the_record_and_the_send_is_unknown() {
    let rig = Rig::new();
    let mut book = Book::open(&rig.home).await.expect("book");
    book.begin(attempt("ta0crash", TITLE)).expect("begin");
    drop(book);
    refused(
        &rig.create("Synthetic other").await,
        "blocked_by_unknown_create",
        json!(false),
    );
    assert_eq!(rig.sends(), 0);
    rig.at(WINDOW);
    done(&rig.create(TITLE).await, "created_verified");
    assert_eq!(rig.sent_id(0), "ta0crash");
}

/// Point 3: a call dropped while the request is in flight leaves its attempt
/// on disk; nothing new is sent after it.
#[tokio::test(start_paused = true)]
async fn a_dropped_call_leaves_its_attempt_on_disk() {
    let rig = Rig::new();
    rig.calendar.fail(Faults {
        hang_create: true,
        ..Faults::default()
    });
    let tool = rig.tool();
    let dropped =
        tokio::time::timeout(std::time::Duration::from_secs(5), tool.execute(args(TITLE))).await;
    assert!(dropped.is_err(), "the call should have been dropped");
    assert_eq!(rig.sends(), 1);
    rig.heal();
    refused(
        &rig.create("Synthetic other").await,
        "blocked_by_unknown_create",
        json!(false),
    );
    assert_eq!(rig.sends(), 1);
}

/// Point 2: a request that never answers is cut off at the ask timeout and
/// is unknown; `ta approve` has no other timeout.
#[tokio::test(start_paused = true)]
async fn a_request_that_never_answers_is_unknown() {
    let rig = Rig::new();
    rig.calendar.fail(Faults {
        hang_create: true,
        ..Faults::default()
    });
    let out = rig.create(TITLE).await;
    refused(&out, "outcome_unknown", json!("unknown"));
}

/// Point 4: two creates at once send one request; the other sees it as
/// unknown, whatever its title.
#[tokio::test]
async fn two_concurrent_creates_send_one_request() {
    for second in [TITLE, "Synthetic other"] {
        let rig = Rig::new();
        rig.lose_request();
        let (a, b) = tokio::join!(rig.create(TITLE), rig.create(second));
        assert!(a.is_error() && b.is_error(), "{a:?} {b:?}");
        assert_eq!(rig.sends(), 1, "{a:?} {b:?}");
    }
}

/// Point 4: the unknown create holds its own calendar, under either name of
/// the primary one, and no other.
#[tokio::test]
async fn an_unknown_create_blocks_only_its_own_calendar() {
    let on = |calendar: &str| alpha_row(&format!("calendar = \"{calendar}\"\n"));
    let other_account = |calendar: &str| on(calendar).replace(ALPHA_ACCOUNT, "beta-cal");
    for (first, second, blocked) in [
        (alpha_row(""), on("one@example.com"), true),
        (on("one@example.com"), alpha_row(""), true),
        (on("one@example.com"), on("ONE@example.com"), true),
        (
            on("one@example.com"),
            other_account("one@example.com"),
            true,
        ),
        (on("one@example.com"), on("two@example.com"), false),
        (alpha_row(""), other_account("primary"), false),
    ] {
        let rig = Rig::new();
        rig.configure(&first);
        rig.lose_request();
        rig.create(TITLE).await;
        rig.heal();
        rig.configure(&second);
        let out = rig.create("Synthetic other").await;
        if blocked {
            refused(&out, "blocked_by_unknown_create", json!(false));
        } else {
            done(&out, "created_verified");
        }
    }
}

/// #13784 (F6): an unknown create on one account's `primary` holds an address
/// another account names, in both orders, for the same and a changed request.
/// The other account never reads `primary` to settle it: that is its own
/// calendar. The reverse order reads the address, a real calendar id.
#[tokio::test]
async fn an_unknown_create_on_primary_holds_its_address_under_another_account() {
    const ADDRESS: &str = "one@example.com";
    let on = |calendar: &str| alpha_row(&format!("calendar = \"{calendar}\"\n"));
    let other_account = |calendar: &str| on(calendar).replace(ALPHA_ACCOUNT, "beta-cal");
    for (first, second, reader) in [
        (alpha_row(""), other_account(ADDRESS), None),
        (other_account(ADDRESS), alpha_row(""), Some(ALPHA_ACCOUNT)),
    ] {
        for (title, status, written) in [
            (TITLE, "outcome_unknown", json!("unknown")),
            ("Synthetic other", "blocked_by_unknown_create", json!(false)),
        ] {
            let rig = Rig::new();
            rig.configure(&first);
            rig.lose_request();
            rig.create(TITLE).await;
            rig.heal();
            rig.configure(&second);
            let out = rig.create(title).await;
            assert_eq!(rig.sends(), 1, "{title}: a second create was sent");
            let reads = rig.calendar.of("get");
            match reader {
                // No read can settle it, so even the same request is blocked.
                None => {
                    refused(&out, "blocked_by_unknown_create", json!(false));
                    let on_primary = reads
                        .iter()
                        .filter(|c| c.account != ALPHA_ACCOUNT && c.calendar_id == "primary");
                    assert_eq!(
                        on_primary.count(),
                        0,
                        "{title}: primary read by another account"
                    );
                }
                Some(account) => {
                    refused(&out, status, written.clone());
                    assert!(
                        reads
                            .iter()
                            .any(|c| c.account == account && c.calendar_id == ADDRESS),
                        "{title}: the address was not read"
                    );
                }
            }
        }
    }
}

/// The window is longer than the ask timeout, also one the owner raised, and
/// is fixed in the record when the create is sent.
#[tokio::test]
async fn the_settle_window_outlasts_the_ask_timeout() {
    assert_eq!(settle_secs(120), 900);
    for timeout in [1, 120, 899, 900, 3600, 86_400] {
        assert!(settle_secs(timeout) > timeout, "{timeout}");
    }
    let rig = Rig::new();
    rig.configure(&format!("{}\n[ask]\ntimeout_secs = 1000\n", alpha_row("")));
    rig.lose_request();
    rig.create(TITLE).await;
    rig.heal();
    rig.configure(&alpha_row(""));
    rig.at(3999);
    refused(
        &rig.create(TITLE).await,
        "outcome_unknown",
        json!("unknown"),
    );
    rig.at(4000);
    done(&rig.create(TITLE).await, "created_verified");
}

/// Point 6: a record that cannot be read or parsed refuses every create
/// before any calendar call; it is never "no earlier attempt".
#[tokio::test]
async fn an_unusable_record_refuses_every_create() {
    let good = serde_json::to_string(&CreateRecord::Attempt(attempt("ta0one", TITLE)));
    let good = good.expect("line");
    let newer = good.replace("\"v\":1", "\"v\":2");
    assert_ne!(good, newer);
    for damaged in [
        "not json\n".to_string(),
        format!("{}\n{good}\n", &good[..40]),
        format!("{newer}\n"),
        "\0\0\0\0\n".to_string(),
    ] {
        let rig = Rig::new();
        let path = Book::path_for(&rig.home);
        std::fs::create_dir_all(rig.home.stores_dir()).expect("stores");
        std::fs::write(&path, &damaged).expect("write");
        let out = rig.create(TITLE).await;
        refused(&out, "not_written", json!(false));
        assert!(rig.calendar.of("get").is_empty() && rig.sends() == 0);
        assert_eq!(rig.record(), damaged, "the file is left as it was");
    }
    let rig = Rig::new();
    std::fs::create_dir_all(Book::path_for(&rig.home)).expect("a directory in its place");
    refused(&rig.create(TITLE).await, "not_written", json!(false));
    assert_eq!(rig.sends(), 0);
}

/// Point 6: a crash while appending leaves an unterminated line, whose create
/// was never sent; the earlier attempts before it still count.
#[tokio::test]
async fn an_unterminated_line_does_not_hide_an_earlier_attempt() {
    let rig = Rig::new();
    rig.lose_request();
    rig.create(TITLE).await;
    rig.heal();
    let torn = format!("{}{{\"rec\":\"attempt\",\"v\":1,\"att", rig.record());
    std::fs::write(Book::path_for(&rig.home), torn).expect("write");
    refused(
        &rig.create("Synthetic other").await,
        "blocked_by_unknown_create",
        json!(false),
    );
    assert_eq!(rig.sends(), 1);
}

/// Point 6: the file stays bounded over many creates, and the cleanup never
/// drops an unresolved attempt, however old.
#[tokio::test]
async fn cleanup_drops_finished_and_keeps_unresolved_records() {
    let rig = Rig::new();
    let mut book = Book::open(&rig.home).await.expect("book");
    book.begin(attempt("ta0open", TITLE)).expect("begin");
    for n in 0..MAX_LINES {
        let next = attempt(&format!("ta{n}"), "Synthetic finished");
        book.begin(next.clone()).expect("begin");
        book.settle(&next, End::Found, START).expect("settle");
        let lines = rig.record().lines().count();
        assert!(lines <= MAX_LINES + 2, "{lines} lines after {n}");
    }
    drop(book);

    let book = Book::open(&rig.home).await.expect("reopen");
    let open = book.earlier(ALPHA_ACCOUNT, "primary", "another request");
    let ids: Vec<&str> = open.iter().map(|e| e.attempt.event_id.as_str()).collect();
    assert_eq!(ids, ["ta0open"]);
    drop(book);
    refused(
        &rig.create("Synthetic other").await,
        "blocked_by_unknown_create",
        json!(false),
    );
}

/// Point 6: a cleanup keeps every unresolved attempt and the newest finished
/// ones, each with its end.
#[test]
fn a_cleanup_keeps_the_newest_finished_attempts() {
    let mut records = Vec::new();
    for n in 0..2 * KEEP_FINISHED {
        let one = attempt(&format!("ta{n}"), TITLE);
        records.push(CreateRecord::Attempt(one.clone()));
        if n % 10 != 0 {
            records.push(settled(&one, End::Absent));
        }
    }
    let before = fold(&records);
    let after = fold(&kept(&records));
    let open = |entries: &[super::create_book::Entry]| -> HashSet<String> {
        let open = entries.iter().filter(|e| e.end.is_none());
        open.map(|e| e.attempt.event_id.clone()).collect()
    };
    assert_eq!(open(&before).len(), 10);
    assert_eq!(open(&before), open(&after));
    let finished: Vec<_> = before.into_iter().filter(|e| e.end.is_some()).collect();
    let left: Vec<_> = after.into_iter().filter(|e| e.end.is_some()).collect();
    assert_eq!(left.as_slice(), &finished[finished.len() - KEEP_FINISHED..]);
}

/// A slow process that settles an older send of an id does not close the
/// newer send; an event it found does, since the id is then spent.
#[test]
fn a_late_settle_does_not_close_a_newer_send() {
    let first = attempt("ta0same", TITLE);
    let mut second = first.clone();
    second.attempt = "try-second".to_string();
    let resent = vec![
        CreateRecord::Attempt(first.clone()),
        settled(&first, End::Absent),
        CreateRecord::Attempt(second),
    ];
    for (end, want) in [
        (End::NotWritten, None),
        (End::Absent, None),
        (End::Found, Some(End::Found)),
    ] {
        let mut records = resent.clone();
        records.push(settled(&first, end));
        let entries = fold(&records);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].end, want, "{end:?}");
    }
}
