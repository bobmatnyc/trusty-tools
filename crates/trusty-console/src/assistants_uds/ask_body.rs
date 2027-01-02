//! The body of `POST /api/console/assistants/{id}/ask`, read and checked
//! before any dial (#11748).
//!
//! Why: every refusal a caller can act on is made here, from the body alone.
//! #14330: split out of `ask_route.rs` for the SLOC cap; the items are
//! unchanged.
//! What: [`read_body`] reads at most [`MAX_ASK_BODY_BYTES`]; [`parse_question`]
//! parses the [`AskBody`] and checks each field, or names its [`Refusal`].
//! Test: `tests/assistants_ask.rs`, `gate_tests.rs`.

use axum::body::{Body, Bytes};
use axum::http::StatusCode;
use serde::Deserialize;

use super::ask_route::{MAX_ASK_BODY_BYTES, MAX_QUESTION_BYTES};
use super::{FilesSession, TurnInput};

/// The ask body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AskBody {
    pub(super) question: String,
    /// #12832 Dc4: the chat thread whose file store the ask saves into.
    #[serde(default)]
    pub(super) thread_id: Option<String>,
    /// #12453: the window-thread key, forwarded to the daemon; absent is the
    /// instance's one plain-ask thread.
    #[serde(default)]
    pub(super) thread_key: Option<String>,
    /// #12945: the UI family the client reports; display only. Checked by
    /// [`valid_client_surface`] and refused, never forwarded, when it fails.
    #[serde(default)]
    pub(super) client_surface: Option<String>,
    #[serde(default)]
    pub(super) reply_feedback: Vec<(String, bool)>,
    /// #13525 `"digest"`, #14459 `"shortcut_result"` or absent; any other value
    /// is refused, never forwarded. Both only take rights away from the turn.
    #[serde(default)]
    pub(super) kind: Option<String>,
    /// #14330: the message's files, as upload names in the thread's store.
    #[serde(default)]
    pub(super) attachments: Vec<String>,
    /// #14811: `true` marks a spoken turn; it only removes rights. Any value
    /// but a JSON boolean, `null` included, is a `400` before any dial.
    #[serde(default, deserialize_with = "present")]
    pub(super) spoken: Option<bool>,
    /// #14811: `"typed"` or `"spoken"`, how the owner gave the turn. Any
    /// other value, `null` included, is a `400` before any dial. Only a typed
    /// mark lets the daemon grant an owner chat yes with no Touch ID.
    #[serde(default, deserialize_with = "present")]
    pub(super) input: Option<TurnInput>,
}

impl AskBody {
    /// The mark the console forwards (#14811): spoken when `spoken` is `true`
    /// or `input` says spoken, typed only when `input` says typed and
    /// nothing says spoken, else no mark. It fails closed.
    /// Test: `ask_forwards_the_input_mark_at_protocol_9` (`tests/assistants_ask.rs`).
    pub(super) fn turn_input(&self) -> Option<TurnInput> {
        if self.spoken == Some(true) || self.input == Some(TurnInput::Spoken) {
            return Some(TurnInput::Spoken);
        }
        self.input
    }
}

/// A field that, when present, must parse as `T`; `null` is refused too (#14811).
/// Test: `ask_with_a_non_boolean_spoken_is_400_and_never_dials`,
/// `ask_with_a_malformed_input_mark_is_400_and_never_dials` (`tests/assistants_ask.rs`).
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

/// Most files one ask names; a mirror of trusty-assistants'
/// `ask/attachments_input.rs` `MAX_ATTACHMENTS_PER_ASK`.
/// Test: `assistants_uds::tests::the_attachment_contract_matches_the_source`.
pub(crate) const MAX_ATTACHMENTS_PER_ASK: usize = 5;

/// Whether `name` is `att_`, 16 lower-case hex digits, `-` and 1 to 100 of
/// `[A-Za-z0-9._ -]`: trusty-assistants' `AttachmentName::parse`. It holds no
/// separator, so it names no other directory.
/// Test: `ask_with_bad_attachments_is_400_and_never_dials` (`tests/assistants_ask.rs`),
/// `assistants_uds::tests::the_attachment_contract_matches_the_source`.
fn valid_attachment(name: &str) -> bool {
    let shaped = name.strip_prefix("att_").and_then(|r| r.split_once('-'));
    shaped.is_some_and(|(hex, name)| {
        hex.len() == 16
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            && (1..=100).contains(&name.len())
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-'))
    })
}

/// Longest `client_surface` accepted; the longest known value is 6 bytes.
pub(crate) const MAX_CLIENT_SURFACE_LEN: usize = 32;

/// Whether `surface` is 1 to [`MAX_CLIENT_SURFACE_LEN`] lower-case ASCII
/// letters, digits, `_` or `-` (#12945). A token outside trusty-assistants'
/// list is forwarded and printed there as `unknown`.
/// Test: `ask_with_a_bad_client_surface_is_400_and_never_dials` (`tests/assistants_ask.rs`).
fn valid_client_surface(surface: &str) -> bool {
    !surface.is_empty()
        && surface.len() <= MAX_CLIENT_SURFACE_LEN
        && surface
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Longest window-thread key; a mirror of trusty-assistants'
/// `ask/owner_turns.rs` `MAX_THREAD_KEY_LEN`.
/// Test: `assistants_uds::tests::the_mirrored_constants_match_the_source`.
pub(crate) const MAX_THREAD_KEY_LEN: usize = 64;

/// Whether `key` is 1 to [`MAX_THREAD_KEY_LEN`] ASCII letters, digits, `_`
/// or `-`: trusty-assistants' `valid_thread_key`, checked here for a `400`.
/// Test: `ask_with_a_bad_thread_key_is_400` (`tests/assistants_ask.rs`).
fn valid_thread_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_THREAD_KEY_LEN
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A refusal before any dial: status, log outcome, message.
pub(super) type Refusal = (StatusCode, &'static str, String);

/// Read `body`, at most [`MAX_ASK_BODY_BYTES`]: `413` past the cap, `400` on
/// any other read error.
///
/// Why: #11754 — the handler reads the body itself, after its admission check,
/// so the cap holds even without the route's `DefaultBodyLimit` layer.
/// Test: `gate_tests::an_admitted_body_over_the_cap_is_413`,
/// `gate_tests::an_admitted_body_read_error_is_400`.
pub(super) async fn read_body(body: Body) -> Result<Bytes, Refusal> {
    axum::body::to_bytes(body, MAX_ASK_BODY_BYTES)
        .await
        .map_err(|e| {
            let inner = e.into_inner();
            let mut source: Option<&(dyn std::error::Error + 'static)> = Some(inner.as_ref());
            let mut over_cap = false;
            while let Some(err) = source {
                if err.is::<http_body_util::LengthLimitError>() {
                    over_cap = true;
                    break;
                }
                source = err.source();
            }
            let (status, outcome) = if over_cap {
                (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large")
            } else {
                (StatusCode::BAD_REQUEST, "body_unreadable")
            };
            let message =
                format!("the request body is over {MAX_ASK_BODY_BYTES} bytes or unreadable");
            (status, outcome, message)
        })
}

/// The checked body and its files session, or why it is refused.
/// Test: `ask_with_an_oversize_question_is_413`, `ask_with_a_blank_question_is_400`,
/// `ask_with_a_bad_thread_id_is_400_before_the_daemon`,
/// `ask_with_a_bad_thread_key_is_400`,
/// `ask_with_a_bad_client_surface_is_400_and_never_dials`,
/// `ask_with_bad_attachments_is_400_and_never_dials`,
/// `ask_forwards_kind_digest_and_refuses_any_other_kind` (`tests/assistants_ask.rs`).
pub(super) fn parse_question(
    body: Result<Bytes, Refusal>,
) -> Result<(AskBody, Option<FilesSession>), Refusal> {
    let bytes = body?;
    let parsed: AskBody = serde_json::from_slice(&bytes).map_err(|e| {
        (
            StatusCode::BAD_REQUEST,
            "bad_body",
            format!(
                "the body must be {{\"question\": \"…\", \"thread_id\"?: \"thr_…\", \
                 \"kind\"?: \"digest\", \"spoken\"?: true, \"input\"?: \"typed\"}}: {e}"
            ),
        )
    })?;
    if parsed.question.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            "blank_question",
            "the question may not be blank".into(),
        ));
    }
    if parsed.question.len() > MAX_QUESTION_BYTES {
        return Err((
            StatusCode::PAYLOAD_TOO_LARGE,
            "question_too_large",
            format!("a question is at most {MAX_QUESTION_BYTES} bytes"),
        ));
    }
    if !parsed.reply_feedback.is_empty()
        && (parsed.thread_key.is_none()
            || parsed.thread_id != parsed.thread_key
            || parsed.kind.is_some()
            || parsed.reply_feedback.len() > 8
            || parsed.reply_feedback.iter().any(|(digest, _)| {
                digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            }))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_reply_feedback",
            "expected up to eight ratings for this conversation".into(),
        ));
    }
    // #12832 Dc4: refused here, never sent, so a bad id saves nothing anywhere.
    let files_session = parsed
        .thread_id
        .as_deref()
        .map(FilesSession::parse)
        .transpose()
        .map_err(|reason| (StatusCode::BAD_REQUEST, "bad_thread_id", reason))?;
    if parsed
        .thread_key
        .as_deref()
        .is_some_and(|k| !valid_thread_key(k))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_thread_key",
            format!(
                "thread_key must be 1 to {MAX_THREAD_KEY_LEN} ASCII letters, digits, `_` or `-`"
            ),
        ));
    }
    // #12945: refused, never forwarded; the caller's text reaches no daemon.
    if parsed
        .client_surface
        .as_deref()
        .is_some_and(|s| !valid_client_surface(s))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_client_surface",
            format!(
                "client_surface must be 1 to {MAX_CLIENT_SURFACE_LEN} lower-case ASCII letters, \
                 digits, `_` or `-`"
            ),
        ));
    }
    // #13525, #14459: only the two kinds that hold a turn back.
    if parsed
        .kind
        .as_deref()
        .is_some_and(|k| !matches!(k, "digest" | "shortcut_result"))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_kind",
            "kind must be \"digest\", \"shortcut_result\" or absent".into(),
        ));
    }
    // #14330: files need the thread that holds them and a plain ask.
    if !parsed.attachments.is_empty()
        && (files_session.is_none()
            || parsed.kind.is_some()
            || parsed.attachments.len() > MAX_ATTACHMENTS_PER_ASK
            || !parsed.attachments.iter().all(|n| valid_attachment(n)))
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "bad_attachments",
            format!(
                "attachments must be at most {MAX_ATTACHMENTS_PER_ASK} upload names of thread_id, \
                 on an ask without kind"
            ),
        ));
    }
    Ok((parsed, files_session))
}
