//! Session event model for the SESSCTL control plane.
//!
//! Why: every session in the registry fan-outs its lifecycle and output events
//! to all registered observers via a `broadcast` channel. Having a single,
//! well-typed event enum means observers get structured data at zero per-byte
//! allocation cost in the non-matching path, and the compiler ensures all
//! variants are handled.
//! What: defines [`SessionEvent`] (§7.3 of SPEC-SESSCTL-01), plus supporting
//! types [`ActivityKind`], [`StreamJsonEvent`], [`StopReason`], and
//! [`BackendKind`].
//! Test: `session_event_serialize`, `session_event_variant_names_cover_all`,
//! `activity_kind_serde_round_trip`, `stop_reason_display` in the inline test
//! module. Observer-dispatch coverage in `registry` tests.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use super::id::ControlSessionId;

/// The kind of execution backend that produced the event.
///
/// Why: observers that render output differently for stream-JSON vs. tmux
/// need to know the source without inspecting `structured` field nullness.
/// What: two-variant enum serialized as lowercase string.
/// Test: `session_event_serialize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BackendKind {
    /// The `claude -p --output-format stream-json` headless backend.
    StreamJson,
    /// The `tmux send-keys` / `capture-pane` interactive backend.
    Tmux,
}

/// Reason a session was stopped.
///
/// Why: consumers (TUI, SM agent, `tm list`) need to distinguish a requested
/// stop from an error or a natural completion so they can decide what to do.
/// What: one variant per session-exit path (the test lists them by exhaustive
/// match, so this doc carries no count to go stale).
/// Test: `stop_reason_display`, `stop_reason_serde_round_trip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// Operator requested a graceful stop (`tm stop`).
    Requested,
    /// Operator requested a forced stop (`tm stop --force`).
    Forced,
    /// The child process exited with code 0 (stream-JSON: session complete).
    Completed,
    /// The child process exited unexpectedly, and max restarts were exceeded.
    MaxRestartsExceeded,
    /// Auth failure on stream-JSON backend forced an early exit.
    AuthFailed,
}

impl std::fmt::Display for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Requested => f.write_str("requested"),
            Self::Forced => f.write_str("forced"),
            Self::Completed => f.write_str("completed"),
            Self::MaxRestartsExceeded => f.write_str("max-restarts-exceeded"),
            Self::AuthFailed => f.write_str("auth-failed"),
        }
    }
}

/// A single parsed stream-JSON event from `claude -p --output-format stream-json`.
///
/// Why: the stream-JSON wire format is JSON-newline-delimited; parsing it into
/// a typed enum lets the actor emit structured `Output` events without per-byte
/// allocation on the unrecognized-event path.
/// What: wraps the raw JSON value and optionally carries the event type tag
/// extracted from the `type` field.
/// Test: `session_event_serialize`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamJsonEvent {
    /// The `type` field from the Claude stream-JSON envelope.
    pub event_type: String,
    /// The full raw JSON object for this event.
    pub payload: serde_json::Value,
}

/// Activity kinds produced by the §8.2 regex/NLP parse layer.
///
/// Why: observers (SM agent, TUI) need structured labels for activity, not raw
/// bytes, so they can trigger autonomy decisions or render helpful summaries.
/// What: each variant corresponds to a recognizable pattern in session output.
/// Test: `activity_kind_serde_round_trip`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActivityKind {
    /// Claude Code interactive prompt `> ` detected; session awaiting input.
    AwaitingInput,
    /// A tool-use block was detected (`Tool use:` / `Using tool:`).
    ToolUse { name: String },
    /// An error pattern was detected (`Error:` / ANSI error-colored output).
    Error { excerpt: String },
    /// Test result line detected (`Tests passed` / `cargo test` output).
    TestResult { passed: u32, failed: u32 },
    /// Git operation confirmation detected (`git commit` / `git push`).
    GitOp { verb: String },
    /// OAuth or Max login prompt detected.
    AuthPrompt,
    /// Session completed normally (`Session complete` or exit-code 0).
    SessionComplete,
    /// Rate-limit error detected in stderr (§9.2).
    RateLimited,
}

/// The masked pane tail a [`SessionEvent::PendingDecision`] carries (#11065).
///
/// Why: a Decision shows the session's most recent pane lines without a
/// second capture; the text may hold secrets.
/// What: `lines` oldest first, each passed through the Architect pane masker
/// (`trusty_architect::dashboard::views::pane_tail::masked_tail`); `truncated`
/// is true when older lines were dropped. Never raw pane text.
/// Test: `a_burst_of_pane_updates_posts_one_masked_decision_11065`,
/// `pending_decision_without_pane_tail_still_reads_11065`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionPaneTail {
    /// The kept masked lines, oldest first.
    pub lines: Vec<String>,
    /// Older lines than `lines` existed.
    pub truncated: bool,
}

/// Broadcast event emitted by a `SessionActor` to all registered observers.
///
/// Why: all observer types — CLI `tm connect`, TUI display panes, TELUI, and
/// the SM agent — subscribe to the same `broadcast::Sender<SessionEvent>` on
/// `SessionActorHandle.event_tx`. A single well-typed enum keeps the fan-out
/// cheap and keeps every consumer strongly typed.
/// What: one variant per session-lifecycle event in §7.3 of SPEC-SESSCTL-01.
/// The test below lists every variant by exhaustive match, so this doc
/// carries no count to go stale (#13100).
/// Test: `session_event_serialize`, `session_event_variant_names_cover_all`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SessionEvent {
    /// Session backend has started; the actor transitions to `Running`.
    Started {
        session_id: ControlSessionId,
        backend: BackendKind,
        ts: DateTime<Utc>,
    },

    /// Raw output (and optional structured parse) from the backend.
    ///
    /// `structured` is `Some(…)` for the stream-JSON backend and `None` for
    /// the tmux pane-capture path.
    Output {
        session_id: ControlSessionId,
        /// Raw bytes as UTF-8 (best-effort; invalid sequences replaced).
        raw: String,
        structured: Option<StreamJsonEvent>,
        ts: DateTime<Utc>,
    },

    /// Regex/NLP parse layer (§8.2) identified a recognizable activity.
    ActivityParsed {
        session_id: ControlSessionId,
        kind: ActivityKind,
        summary: String,
        ts: DateTime<Utc>,
    },

    /// The session is awaiting a decision from the operator or SM agent.
    ///
    /// #11065: posted by the actor's debounced push (`control::pane_push`),
    /// once per quiet period, never once per pane update.
    PendingDecision {
        session_id: ControlSessionId,
        prompt: String,
        proposed_default: Option<String>,
        ts: DateTime<Utc>,
        /// The session's last pane lines, masked. Absent on the wire when
        /// `None`; an older event without the key reads as `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pane_tail: Option<DecisionPaneTail>,
    },

    /// The backend restarted after a crash (§3.1).
    ///
    /// `context_lost` is always `true` in alpha-1 (no history replay; see §13.3).
    Restarted {
        session_id: ControlSessionId,
        attempt: u8,
        context_lost: bool,
        ts: DateTime<Utc>,
    },

    /// A best-effort observer fell behind the broadcast ring-buffer (§6.1).
    ///
    /// The observer MUST re-sync state from `GET /sessions/{id}` before
    /// resuming event-driven logic.
    ObserverLagged {
        session_id: ControlSessionId,
        dropped: u64,
    },

    /// A critical observer (e.g. SM agent) lagged; session → `AwaitingIntervention`.
    ///
    /// Unlike `ObserverLagged`, this is NOT silently resubscribed — recovery
    /// requires an explicit SM-agent re-attach or session re-launch.
    ObserverCriticalLag {
        session_id: ControlSessionId,
        dropped: u64,
    },

    /// Auth failed on the stream-JSON backend (terminal error; requires re-launch).
    AuthFailed {
        session_id: ControlSessionId,
        backend: BackendKind,
        reason: String,
        ts: DateTime<Utc>,
    },

    /// Session reached a terminal stopped state.
    Stopped {
        session_id: ControlSessionId,
        reason: StopReason,
        ts: DateTime<Utc>,
    },

    /// Session failed (max restarts exceeded or unrecoverable error).
    Failed {
        session_id: ControlSessionId,
        reason: String,
        ts: DateTime<Utc>,
    },
}

impl SessionEvent {
    /// Extract the session ID from any variant.
    ///
    /// Why: routing code that needs to demux events by session ID shouldn't
    /// have to match every variant.
    /// What: returns a reference to the `ControlSessionId` embedded in the
    /// variant's `session_id` field.
    /// Test: `session_event_session_id_accessor`.
    pub fn session_id(&self) -> &ControlSessionId {
        match self {
            Self::Started { session_id, .. }
            | Self::Output { session_id, .. }
            | Self::ActivityParsed { session_id, .. }
            | Self::PendingDecision { session_id, .. }
            | Self::Restarted { session_id, .. }
            | Self::ObserverLagged { session_id, .. }
            | Self::ObserverCriticalLag { session_id, .. }
            | Self::AuthFailed { session_id, .. }
            | Self::Stopped { session_id, .. }
            | Self::Failed { session_id, .. } => session_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_reason_display() {
        assert_eq!(StopReason::Requested.to_string(), "requested");
        assert_eq!(StopReason::Completed.to_string(), "completed");
        assert_eq!(
            StopReason::MaxRestartsExceeded.to_string(),
            "max-restarts-exceeded"
        );
        assert_eq!(StopReason::AuthFailed.to_string(), "auth-failed");
    }

    #[test]
    fn session_event_serialize() {
        let id = ControlSessionId::new("my-proj", 0);
        let event = SessionEvent::Started {
            session_id: id.clone(),
            backend: BackendKind::StreamJson,
            ts: Utc::now(),
        };
        let json = serde_json::to_string(&event).expect("serialize");
        let back: SessionEvent = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.session_id(), &id);
    }

    #[test]
    fn session_event_session_id_accessor() {
        let id = ControlSessionId::new("p", 5);
        let event = SessionEvent::Failed {
            session_id: id.clone(),
            reason: "test".into(),
            ts: Utc::now(),
        };
        assert_eq!(event.session_id(), &id);
    }

    #[test]
    fn backend_kind_serializes_kebab_case() {
        let json = serde_json::to_string(&BackendKind::StreamJson).unwrap();
        assert_eq!(json, "\"stream-json\"");
        let json = serde_json::to_string(&BackendKind::Tmux).unwrap();
        assert_eq!(json, "\"tmux\"");
    }

    /// #11065: a `PendingDecision` written before `pane_tail` existed still
    /// reads, and a `None` tail adds no key to the wire.
    #[test]
    fn pending_decision_without_pane_tail_still_reads_11065() {
        let id = ControlSessionId::new("p", 1);
        let old = serde_json::json!({"PendingDecision": {
            "session_id": id, "prompt": "Proceed?", "proposed_default": null,
            "ts": "2026-12-08T00:00:00Z"
        }});
        let back: SessionEvent = serde_json::from_value(old).expect("old shape reads");
        assert!(matches!(
            &back,
            SessionEvent::PendingDecision {
                pane_tail: None,
                ..
            }
        ));
        let json = serde_json::to_value(&back).expect("serialize");
        assert!(json["PendingDecision"].get("pane_tail").is_none(), "{json}");
    }

    /// #13100: the variant name of `event`. No `_` arm, so a new
    /// `SessionEvent` variant fails to compile here until it is listed.
    fn session_event_variant_name(event: &SessionEvent) -> &'static str {
        match event {
            SessionEvent::Started { .. } => "Started",
            SessionEvent::Output { .. } => "Output",
            SessionEvent::ActivityParsed { .. } => "ActivityParsed",
            SessionEvent::PendingDecision { .. } => "PendingDecision",
            SessionEvent::Restarted { .. } => "Restarted",
            SessionEvent::ObserverLagged { .. } => "ObserverLagged",
            SessionEvent::ObserverCriticalLag { .. } => "ObserverCriticalLag",
            SessionEvent::AuthFailed { .. } => "AuthFailed",
            SessionEvent::Stopped { .. } => "Stopped",
            SessionEvent::Failed { .. } => "Failed",
        }
    }

    /// #13100: every `SessionEvent` variant is listed, and each one goes on
    /// the wire tagged with its own variant name and reads back as itself.
    #[test]
    fn session_event_variant_names_cover_all() {
        let id = ControlSessionId::new("p", 0);
        let ts = Utc::now();
        let events = vec![
            SessionEvent::Started {
                session_id: id.clone(),
                backend: BackendKind::Tmux,
                ts,
            },
            SessionEvent::Output {
                session_id: id.clone(),
                raw: "hello".into(),
                structured: None,
                ts,
            },
            SessionEvent::ActivityParsed {
                session_id: id.clone(),
                kind: ActivityKind::AwaitingInput,
                summary: "prompt".into(),
                ts,
            },
            SessionEvent::PendingDecision {
                session_id: id.clone(),
                prompt: "Proceed?".into(),
                proposed_default: Some("y".into()),
                ts,
                pane_tail: None,
            },
            SessionEvent::Restarted {
                session_id: id.clone(),
                attempt: 1,
                context_lost: true,
                ts,
            },
            SessionEvent::ObserverLagged {
                session_id: id.clone(),
                dropped: 3,
            },
            SessionEvent::ObserverCriticalLag {
                session_id: id.clone(),
                dropped: 4,
            },
            SessionEvent::AuthFailed {
                session_id: id.clone(),
                backend: BackendKind::StreamJson,
                reason: "expired".into(),
                ts,
            },
            SessionEvent::Stopped {
                session_id: id.clone(),
                reason: StopReason::Requested,
                ts,
            },
            SessionEvent::Failed {
                session_id: id.clone(),
                reason: "boom".into(),
                ts,
            },
        ];
        let names: Vec<&str> = events.iter().map(session_event_variant_name).collect();
        assert_eq!(
            names,
            [
                "Started",
                "Output",
                "ActivityParsed",
                "PendingDecision",
                "Restarted",
                "ObserverLagged",
                "ObserverCriticalLag",
                "AuthFailed",
                "Stopped",
                "Failed",
            ],
            "one sample per SessionEvent variant"
        );
        for (event, name) in events.iter().zip(names) {
            let json = serde_json::to_value(event).expect("serialize");
            let tags: Vec<&String> = json.as_object().expect("tagged object").keys().collect();
            assert_eq!(tags, [name], "wire tag for {name}: {json}");
            let back: SessionEvent = serde_json::from_value(json).expect("deserialize");
            assert_eq!(session_event_variant_name(&back), name);
            assert_eq!(back.session_id(), &id);
        }
    }

    /// #13100: the variant name of `kind`. No `_` arm, so a new
    /// `ActivityKind` variant fails to compile here until it is listed.
    fn activity_kind_variant_name(kind: &ActivityKind) -> &'static str {
        match kind {
            ActivityKind::AwaitingInput => "AwaitingInput",
            ActivityKind::ToolUse { .. } => "ToolUse",
            ActivityKind::Error { .. } => "Error",
            ActivityKind::TestResult { .. } => "TestResult",
            ActivityKind::GitOp { .. } => "GitOp",
            ActivityKind::AuthPrompt => "AuthPrompt",
            ActivityKind::SessionComplete => "SessionComplete",
            ActivityKind::RateLimited => "RateLimited",
        }
    }

    /// #13100: every `ActivityKind` variant, fields included, survives JSON.
    #[test]
    fn activity_kind_serde_round_trip() {
        let kinds = vec![
            ActivityKind::AwaitingInput,
            ActivityKind::ToolUse {
                name: "Bash".into(),
            },
            ActivityKind::Error {
                excerpt: "Error: no such file".into(),
            },
            ActivityKind::TestResult {
                passed: 7,
                failed: 2,
            },
            ActivityKind::GitOp {
                verb: "push".into(),
            },
            ActivityKind::AuthPrompt,
            ActivityKind::SessionComplete,
            ActivityKind::RateLimited,
        ];
        let names: Vec<&str> = kinds.iter().map(activity_kind_variant_name).collect();
        assert_eq!(
            names,
            [
                "AwaitingInput",
                "ToolUse",
                "Error",
                "TestResult",
                "GitOp",
                "AuthPrompt",
                "SessionComplete",
                "RateLimited",
            ],
            "one sample per ActivityKind variant"
        );
        for kind in kinds {
            let json = serde_json::to_string(&kind).expect("serialize");
            let back: ActivityKind = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(back, kind, "round trip of {json}");
        }
    }

    /// #13101: the variant name of `reason`. No `_` arm, so a new
    /// `StopReason` variant fails to compile here until it is listed.
    fn stop_reason_variant_name(reason: &StopReason) -> &'static str {
        match reason {
            StopReason::Requested => "Requested",
            StopReason::Forced => "Forced",
            StopReason::Completed => "Completed",
            StopReason::MaxRestartsExceeded => "MaxRestartsExceeded",
            StopReason::AuthFailed => "AuthFailed",
        }
    }

    /// #13101: every `StopReason` variant goes on the wire as its variant
    /// name and reads back as itself.
    #[test]
    fn stop_reason_serde_round_trip() {
        let reasons = [
            StopReason::Requested,
            StopReason::Forced,
            StopReason::Completed,
            StopReason::MaxRestartsExceeded,
            StopReason::AuthFailed,
        ];
        let names: Vec<&str> = reasons.iter().map(stop_reason_variant_name).collect();
        assert_eq!(
            names,
            [
                "Requested",
                "Forced",
                "Completed",
                "MaxRestartsExceeded",
                "AuthFailed",
            ],
            "one sample per StopReason variant"
        );
        for (reason, name) in reasons.iter().zip(names) {
            let json = serde_json::to_string(reason).expect("serialize");
            assert_eq!(json, format!("\"{name}\""), "wire form of {name}");
            let back: StopReason = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(&back, reason, "round trip of {json}");
        }
    }
}
