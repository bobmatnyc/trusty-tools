//! Tests for the usage of a micro run's failed model calls (#13793).
//!
//! Why: a failed call may be charged and reports no figures, so the run's totals
//! must not read as known after one.
//! What: each test starts the run the way the daemon does and reads the meter
//! line and the stored record. `uncertain_calls` is the record's count of failed
//! calls that may have been charged; they are no turns.
//! Test: each function is its own test case.

use trusty_common::inference::registry::ProviderId;

use super::*;

/// Errors raised before anything is sent, so nothing can be charged.
const UNSENT: [Case<InferenceError>; 6] = [
    ("missing config", || {
        InferenceError::MissingConfig("no provider is set up".to_string())
    }),
    ("missing credential", || InferenceError::MissingCredential {
        provider: ProviderId::OpenRouter,
    }),
    ("missing AWS credential", || {
        InferenceError::Bedrock(BedrockError::MissingCredential("none found".to_string()))
    }),
    ("no adapter", || InferenceError::NoAdapterRegistered {
        provider: ProviderId::Fireworks,
    }),
    ("unsupported", || {
        InferenceError::Unsupported("vision".to_string())
    }),
    ("unsupported capability", || {
        InferenceError::UnsupportedCapability {
            provider: ProviderId::Local,
            capability: "structured_output",
        }
    }),
];

fn unavailable() -> InferenceError {
    InferenceError::Api {
        status: 503,
        body: "try again".to_string(),
    }
}

/// The record has `turns` turns, `failed` failed calls and no known total.
fn assert_uncertain(record: &Value, turns: usize, failed: usize, case: &str) {
    assert_eq!(record["tokens_unknown"], true, "{case}: {record}");
    assert!(record["cost_usd"].is_null(), "{case}: {record}");
    assert!(record["usage"]["cost_usd"].is_null(), "{case}: {record}");
    let recorded = record["turns"].as_array().map(Vec::len);
    assert_eq!(recorded, Some(turns), "{case}: a failed call is no turn");
    assert_eq!(record["uncertain_calls"], failed, "{case}: {record}");
}

/// A failed try that a later one makes good leaves the meter and the record
/// unknown. The run itself goes on as before.
#[tokio::test]
async fn a_failure_then_a_good_retry_leaves_the_totals_unknown() {
    let retried: [Case<InferenceError>; 3] = [
        ("connection", || {
            InferenceError::Transport("error sending request".to_string())
        }),
        ("429", || InferenceError::Api {
            status: 429,
            body: "slow down".to_string(),
        }),
        ("503", unavailable),
    ];
    for (case, error) in retried {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![
            Answer::Reply(bash("echo one")),
            Answer::Fail(error),
            Answer::Reply(bash("echo two")),
            Answer::Reply(say("done")),
        ]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(session.status, SessionStatus::Finished, "{case}");
        let requests = llm.requests();
        assert_eq!(requests.len(), 4, "{case}");
        let (first, retry) = (text_of(&requests[1]), text_of(&requests[2]));
        assert_eq!(first, retry, "{case}: the retry is the same request");
        let before = last_line(&requests[1]);
        assert!(before.contains("tokens 10 in"), "{case}: control: {before}");
        let after = last_line(&requests[3]);
        for part in ["2 of 40 turns", "tokens unknown", "cost unknown"] {
            assert!(after.contains(part), "{case}: {part:?}: {after}");
        }
        assert_uncertain(&totals(&chat), 3, 1, case);
    }
}

/// A case name, its error and the number of tries the run makes.
type FailureCase = (&'static str, fn() -> InferenceError, usize);

/// A call that never succeeds leaves the record unknown, and each of its tries
/// is recorded once.
#[tokio::test]
async fn a_failure_without_success_leaves_the_totals_unknown() {
    let failures: [FailureCase; 6] = [
        ("503", unavailable, 3),
        (
            "401",
            || InferenceError::Api {
                status: 401,
                body: "no access".to_string(),
            },
            1,
        ),
        (
            "400",
            || InferenceError::Api {
                status: 400,
                body: "bad request".to_string(),
            },
            1,
        ),
        (
            "unreadable reply",
            || InferenceError::Deserialise {
                message: "expected a value".to_string(),
                body: "<html>".to_string(),
            },
            1,
        ),
        (
            "Bedrock timeout",
            || InferenceError::Bedrock(BedrockError::Timeout("timed out".to_string())),
            1,
        ),
        (
            "unclassified",
            || InferenceError::Provider("something else".to_string()),
            1,
        ),
    ];
    for (case, error, tries) in failures {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![Answer::Reply(bash("echo one")), Answer::Fail(error)]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(session.status, SessionStatus::Failed, "{case}");
        assert_eq!(llm.requests().len(), 1 + tries, "{case}");
        assert_uncertain(&totals(&chat), 1, tries, case);
    }
}

/// A call that another one replaces, after an overflow or for a higher output
/// limit, is recorded too.
#[tokio::test]
async fn a_failure_in_a_replaced_call_leaves_the_totals_unknown() {
    for (case, answers, turns) in [
        (
            "Bedrock overflow",
            vec![
                Answer::Reply(bash("echo one")),
                Answer::Fail(bedrock_overflow),
                Answer::Reply(say("done")),
            ],
            2,
        ),
        (
            "OpenAI overflow",
            vec![
                Answer::Reply(bash("echo one")),
                Answer::Fail(openai_overflow),
                Answer::Reply(say("done")),
            ],
            2,
        ),
        (
            "output limit",
            vec![
                Answer::Reply(say_ending("cut", Some("length"))),
                Answer::Fail(unavailable),
                Answer::Reply(say("done")),
            ],
            2,
        ),
    ] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(answers);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(session.status, SessionStatus::Finished, "{case}");
        assert_eq!(llm.requests().len(), 3, "{case}");
        assert_uncertain(&totals(&chat), turns, 1, case);
    }
}

/// A run that sent nothing has used nothing, and says so.
#[tokio::test]
async fn a_run_that_sent_nothing_has_known_zero_totals() {
    for (case, error) in UNSENT {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![Answer::Fail(error)]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(session.status, SessionStatus::Failed, "{case}");
        let record = totals(&chat);
        assert_known(&record, 0, case);
        assert_eq!(record["cost_usd"], 0.0, "{case}: {record}");
    }
}

/// Control: an error raised before anything is sent keeps the totals of the
/// calls before it.
#[tokio::test]
async fn an_error_before_sending_keeps_known_totals() {
    for (case, error) in UNSENT {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::new(vec![Answer::Reply(bash("echo one")), Answer::Fail(error)]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(session.status, SessionStatus::Failed, "{case}");
        assert_eq!(llm.requests().len(), 2, "{case}");
        let record = totals(&chat);
        assert_known(&record, 1, case);
        assert!(record.get("uncertain_calls").is_none(), "{case}: {record}");
    }
}

/// Control: a reply that overflowed the window reported its usage, so it is a
/// counted call and not a failed one.
#[tokio::test]
async fn a_counted_reply_that_is_replaced_keeps_known_totals() {
    for reason in ["model_context_window_exceeded", "length"] {
        let chat = Chat::new(PLAIN_CARD);
        let llm = Scripted::replies(vec![say_ending("cut", Some(reason)), say("done")]);
        let session = chat.run(&llm, |_| ()).await;

        assert_eq!(session.status, SessionStatus::Finished, "{reason}");
        let record = totals(&chat);
        assert_known(&record, 2, reason);
        assert!(
            record.get("uncertain_calls").is_none(),
            "{reason}: {record}"
        );
    }
}

/// Control: the other modes record a failed call as they always did, which is
/// not at all, with the same number of requests.
#[tokio::test]
async fn the_other_modes_record_a_failed_call_as_before() {
    for mode in [HarnessMode::DailyDriver, HarnessMode::Parity] {
        for (case, answers, status, calls, turns) in [
            (
                "retried",
                vec![Answer::Fail(unavailable), Answer::Reply(say("done"))],
                SessionStatus::Finished,
                2,
                1,
            ),
            (
                "failed later",
                vec![Answer::Reply(bash("echo one")), Answer::Fail(unavailable)],
                SessionStatus::Failed,
                4,
                1,
            ),
            (
                "failed at once",
                vec![Answer::Fail(unavailable)],
                SessionStatus::Failed,
                3,
                0,
            ),
        ] {
            let chat = Chat::new(PLAIN_CARD);
            let llm = Scripted::new(answers);
            let session = chat
                .run(&llm, |p| {
                    p.mode = mode;
                    p.no_delegate = true;
                })
                .await;

            assert_eq!(session.status, status, "{mode:?}: {case}");
            assert_eq!(llm.requests().len(), calls, "{mode:?}: {case}");
            let record = totals(&chat);
            assert_known(&record, turns, case);
            let recorded = record["turns"].as_array().map(Vec::len);
            assert_eq!(recorded, Some(turns), "{mode:?}: {case}: {record}");
            assert!(record.get("uncertain_calls").is_none(), "{record}");
        }
    }
}
