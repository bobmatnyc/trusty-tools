//! #14139: `TCODE_MOCK_LLM` mode selection — an unknown value is an error and
//! never builds the live client; unset or empty takes the normal path.

use std::cell::Cell;
use std::env::VarError;
use std::sync::Arc;

use super::*;

/// Call [`build_llm_client_with`] with a live-client constructor that counts
/// its calls, and return the result with that count.
fn build_counting(
    raw: Result<String, VarError>,
) -> (Result<Arc<dyn InferenceAdapter>, RpcError>, usize) {
    let live_calls = Cell::new(0usize);
    let built = build_llm_client_with(raw, || {
        live_calls.set(live_calls.get() + 1);
        Ok(Arc::new(DispatchingLlmClient::new()))
    });
    (built, live_calls.get())
}

/// Every value that is not exactly a known mode refuses, names the value and
/// the known modes, and never calls the live constructor.
#[test]
fn unknown_mock_mode_refuses_and_never_builds_the_live_client() {
    for value in [
        "echo-typo",
        "ECHO",
        "echo ",
        " echo",
        " ",
        "\t",
        "off",
        "none",
        "0",
        "send_email",
    ] {
        let (built, live_calls) = build_counting(Ok(value.to_string()));
        assert_eq!(live_calls, 0, "{value:?} must never build the live client");
        let Err(err) = built else {
            panic!("{value:?} must refuse, not build a client");
        };
        let message = err.to_string();
        assert!(
            message.contains(&format!("{value:?}")),
            "{value:?}: the error names the value: {message}"
        );
        for known in KNOWN_MOCK_MODES {
            assert!(
                message.contains(known),
                "{value:?}: the error lists {known}: {message}"
            );
        }
    }
}

/// A value that is not valid Unicode also refuses, before any client.
#[cfg(unix)]
#[test]
fn non_unicode_mock_mode_refuses_and_never_builds_the_live_client() {
    use std::os::unix::ffi::OsStringExt;
    let raw = std::ffi::OsString::from_vec(vec![b'e', 0xff, b'o']);
    let (built, live_calls) = build_counting(Err(VarError::NotUnicode(raw)));
    assert_eq!(live_calls, 0);
    assert!(built.is_err(), "a non-Unicode value must refuse");
}

/// Every known mode builds its mock and never the live client.
#[test]
fn every_known_mock_mode_builds_its_mock_and_not_the_live_client() {
    for mode in KNOWN_MOCK_MODES {
        let (built, live_calls) = build_counting(Ok(mode.to_string()));
        assert_eq!(live_calls, 0, "{mode} must not build the live client");
        let client = built.unwrap_or_else(|e| panic!("{mode} must construct: {e:?}"));
        assert_ne!(client.name(), "dispatching", "{mode} must select a mock");
    }
}

/// Unset and empty both take the normal provider path, exactly once.
#[test]
fn unset_or_empty_mock_mode_builds_the_live_client() {
    for raw in [Err(VarError::NotPresent), Ok(String::new())] {
        let label = format!("{raw:?}");
        let (built, live_calls) = build_counting(raw);
        assert_eq!(live_calls, 1, "{label} must build the live client once");
        let client = built.unwrap_or_else(|e| panic!("{label} must construct: {e:?}"));
        assert_eq!(client.name(), "dispatching");
    }
}

/// Through the real env var: a typo refuses, empty and unset take the live
/// path. This one calls the pre-#14139 `build_llm_client` signature, so it is
/// the test that fails on the old fall-through.
#[tokio::test]
async fn env_typo_refuses_while_empty_and_unset_build_the_live_client() {
    let guard = MOCK_LLM_ENV_LOCK.lock().await;
    let mut results = Vec::new();
    for value in [Some("echo-typo"), Some(""), None] {
        // SAFETY: test-only env mutation; serialized by `MOCK_LLM_ENV_LOCK`.
        unsafe {
            match value {
                Some(v) => std::env::set_var(MOCK_LLM_ENV, v),
                None => std::env::remove_var(MOCK_LLM_ENV),
            }
        }
        let built = build_llm_client();
        // SAFETY: as above.
        unsafe {
            std::env::remove_var(MOCK_LLM_ENV);
        }
        results.push((value, built.map(|c| c.name().to_string())));
    }
    drop(guard);

    let (typo, typo_result) = &results[0];
    let Err(err) = typo_result else {
        panic!("{typo:?} must refuse, got {typo_result:?}");
    };
    assert!(err.to_string().contains("\"echo-typo\""), "{err}");
    for (value, result) in &results[1..] {
        assert_eq!(
            result.as_deref().ok(),
            Some("dispatching"),
            "{value:?} takes the normal provider path"
        );
    }
}

/// #14745: the live client refuses an undefined declared profile, naming it,
/// only when the caller asks for the check; unchecked, or with no profile, it
/// builds. No AWS call is made.
#[test]
fn the_live_client_checks_a_declared_profile_only_when_asked() {
    let Err(refused) = live_client(Some("us-east-1"), Some("missing-14745"), true) else {
        panic!("an undefined declared profile was not refused");
    };
    assert!(refused.to_string().contains("'missing-14745'"), "{refused}");
    live_client(Some("us-east-1"), Some("missing-14745"), false)
        .expect("unchecked, the client builds");
    live_client(None, None, true).expect("no declared profile builds");
}
