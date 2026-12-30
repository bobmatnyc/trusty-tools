//! `tcode run-task <agent> <task>` — the M1 cut-line "replay via thin CLI"
//! verb (#2060, vision spec §13).
//!
//! Why: this is the subcommand the cut line names explicitly — a human runs
//! a task via the CLI and SEES it happen, driven entirely over the daemon's
//! JSON-RPC surface (create-or-target a session, `task.run`, `session.attach`,
//! stream events) rather than the legacy in-process `AgentLoop` execution
//! `main.rs`'s `--legacy-in-process` flag still offers (see its module
//! docs for why that path was kept, not removed).
//! What: [`run`] spawns one ephemeral daemon for the whole invocation's
//! lifetime — `task.run` (mints the session), `session.attach` (replay,
//! which will be small-to-empty since attach happens immediately after
//! `task.run` returns), then a poll loop over
//! `StdioRpcClient::next_notification` printing each event via
//! `cli_client::render::render_event_line` (human mode) until
//! `session_done`, a final `session.status` call for the terminal snapshot,
//! and `cli_client::render::exit_code_for_status` for the process exit code.
//! `--json` suppresses the live per-event lines and prints only the final
//! `Session` snapshot as pretty JSON, matching the legacy path's `--json`
//! contract (a single JSON document on stdout). #8155: that snapshot also
//! carries the run's `transcript`, `turns`, `usage` and `cost_usd`. `--mode` (#2059) is passed
//! straight through as `task.run`'s own `mode` param — this function does
//! NOT resolve or validate it; the daemon's `crate::mode::resolve_run_mode`
//! (highest to lowest: `TRUSTY_CODE_MODE` > this param >
//! `.claude/settings.json` > default) is the single source of truth, and
//! the resolved value is printed back (human line and `--json` output both
//! include `Session.mode`).
//! Test: `tests/cli_e2e.rs::run_task_streams_live_events_and_reports_final_status`
//! (the required black-box "replay via thin CLI" case, driven with
//! `TCODE_MOCK_LLM=echo`).

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde_json::json;

use trusty_code::cli_client::StdioRpcClient;
use trusty_code::cli_client::render::{exit_code_for_status, render_event_line};
use trusty_code::events::Event;
use trusty_code::session::Session;

use super::tcode_exe;

/// How often the streaming loop wakes up to re-check for a terminal event.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// `tcode run-task <AGENT> <TASK> [--project P] [--json] [--engineer-model M]
/// [--mode daily-driver|parity|micro] [--timeout-seconds N] [--no-delegate]`.
///
/// Why/What: see module docs. Returns the process exit code the caller
/// should use (mirrors the legacy path's `ExitCode` contract via
/// `exit_code_for_status`). `timeout_seconds` (#2207) is passed straight
/// through as `task.run`'s own `deadline_secs` param — this function does NOT
/// resolve env/default tiers itself; `task::protocol::task_run` ->
/// `task::executor` resolve it the same way the legacy path's
/// `crate::provider::resolve_deadline_secs` does. `no_delegate` (#8031) is
/// likewise passed straight through as `task.run`'s own `no_delegate` param;
/// the daemon is what swaps `delegate_to_agent` for the named agent's own
/// tools. `models` (#8030, #12707) and `max_turns_flag` (#8128) are the ONE
/// exception to "passed straight through": their env tiers
/// (`TCODE_PM_MODEL`, `TCODE_ENGINEER_MODEL`, `TCODE_MAX_TURNS`) are
/// resolved here, in the client
/// process the user's environment belongs to, and sent as explicit
/// `pm_model`/`model_override`/`max_turns` params. (#12518) `TM_MANAGED_SESSION_ID` is
/// resolved here too and sent as `managed_session_id`; a daemon that answers
/// with a different session id fails the invocation.
/// Test: `cli::run_task::tests::run_params_carry_no_delegate`,
/// `cli::run_task::tests::run_params_carry_pm_model_and_max_turns`,
/// `cli::run_task::tests::run_params_carry_managed_session_id`,
/// `cli::run_task::tests::run_task_fails_when_the_daemon_echoes_a_different_session_id`.
// #8031: the 8th argument crosses clippy's arity gate. Every argument is one
// `Command::RunTask` clap field passed straight through, so a bundling struct
// here would only restate the clap variant that already is that bundle.
#[allow(clippy::too_many_arguments)]
pub async fn run(
    project: &Path,
    agent: &str,
    task: &str,
    json_output: bool,
    mode: Option<String>,
    timeout_seconds: Option<u64>,
    no_delegate: bool,
    max_turns_flag: Option<u32>,
    models: trusty_code::provider::ModelSelection,
    coder_mode: Option<String>,
) -> Result<i32> {
    // #8030/#8128: the env tiers are resolved HERE, in the client, not in the
    // daemon — the daemon is a long-lived process whose environment is not
    // this invocation's, so `TCODE_PM_MODEL`/`TCODE_MAX_TURNS` must be read
    // where the user set them and sent over the wire as explicit params.
    // #12518: a set but unreadable cache or window override fails the run
    // here, before the daemon or any model call (the daemon inherits it).
    trusty_code::provider::RequestOverrides::resolved()
        .map_err(|e| anyhow::anyhow!("tcode run-task: {e}"))?;
    // #12707: the model env tiers come from the struct `tcode tui` shares.
    let models = models.resolve_env();
    let max_turns =
        trusty_code::provider::resolve_max_turns(max_turns_flag).map_err(anyhow::Error::msg)?;
    // #12518: a tm pane's session id, resolved in the client like the tiers above.
    let managed_session_id = managed_session_id_from_env_value(
        std::env::var(trusty_code::session::managed_id::MANAGED_SESSION_ID_ENV)
            .ok()
            .as_deref(),
    )?;

    let exe = tcode_exe::resolve()?;
    let mut client = StdioRpcClient::spawn(&exe, project)?;

    let run_params = build_run_params(
        agent,
        task,
        models.engineer_model,
        mode,
        timeout_seconds,
        no_delegate,
        models.pm_model,
        max_turns,
        managed_session_id.clone(),
        RunProviders {
            pm: models.pm_provider,
            engineer: models.engineer_provider,
        },
    );
    let run_params = with_coder_mode(run_params, coder_mode);
    let run_result = client.call("task.run", run_params).await?;
    let session_id = run_result
        .get("session_id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("tcode run-task: daemon did not return a session_id"))?
        .to_string();
    // #12518: never run on under an id tm does not know.
    if let Err(e) = check_managed_echo(managed_session_id.as_deref(), &session_id) {
        // Best effort: the run is already spawned; stopping the child ends it.
        let _ = client.shutdown(Duration::from_secs(5)).await;
        return Err(e);
    }

    let attach_result = client
        .call("session.attach", json!({"session_id": session_id}))
        .await?;
    let replay = attach_result
        .get("events")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut done = false;
    for raw in &replay {
        if let Ok(envelope) =
            serde_json::from_value::<trusty_code::events::SessionEventEnvelope>(raw.clone())
        {
            if !json_output {
                println!("{}", render_event_line(&envelope));
            }
            done = done || matches!(envelope.event, Event::SessionDone { .. });
        }
    }

    while !done {
        match client.next_notification(POLL_INTERVAL).await? {
            Some(envelope) => {
                if !json_output {
                    println!("{}", render_event_line(&envelope));
                }
                done = matches!(envelope.event, Event::SessionDone { .. });
            }
            None => continue,
        }
    }

    let mut status_result = client
        .call("session.status", json!({"session_id": session_id}))
        .await?;
    // #8155: read the run record while THIS daemon still holds it — the
    // ephemeral `serve --stdio` child takes its in-memory session with it on
    // exit. A failed read warns and leaves the snapshot as it was rather than
    // failing a run that finished.
    let run_record = client
        .call("session.get_transcript", json!({"session_id": session_id}))
        .await;
    client.shutdown(Duration::from_secs(5)).await?;
    match &run_record {
        Ok(record) => merge_run_record(&mut status_result, record),
        Err(e) => eprintln!("tcode run-task: could not read the run's usage and transcript: {e}"),
    }

    let session: Session = serde_json::from_value(status_result.clone())
        .map_err(|e| anyhow::anyhow!("tcode run-task: malformed daemon response: {e}"))?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&status_result)
                .map_err(|e| anyhow::anyhow!("tcode run-task: failed to render JSON: {e}"))?
        );
    } else {
        println!(
            "run {}: session={} status={} mode={}",
            if session.status == trusty_code::session::SessionStatus::Finished {
                "finished"
            } else {
                "did not finish cleanly"
            },
            session.id,
            session.status.as_str(),
            session.mode.map(|m| m.as_str()).unwrap_or("unknown")
        );
        // #12453: a failed run says why, not only that it failed.
        if let Some(line) = failure_line(session.result.as_ref()) {
            println!("{line}");
        }
        // #13775: a micro run says how full its context was and its time.
        if let Some(meter) = session.result.as_ref().and_then(|result| result.meter) {
            println!("{meter}");
        }
        if let Some(usage) = status_result.get("usage") {
            // #13775: `null` is a count that a call did not report.
            let count = |name: &str| {
                usage[name]
                    .as_u64()
                    .map_or("unknown".to_string(), |count| count.to_string())
            };
            // #14139: a missing cost is unknown in every mode.
            println!(
                "usage: {} turns, {} prompt / {} completion tokens, cost {}",
                status_result["turns"],
                count("prompt_tokens"),
                count("completion_tokens"),
                status_result["cost_usd"]
                    .as_f64()
                    .map(|c| format!("${c:.4}"))
                    .unwrap_or_else(|| "unknown".to_string())
            );
        }
    }

    Ok(exit_code_for_status(session.status).code())
}

/// The token counts of one `usage` object.
const TOKEN_COUNTS: [&str; 4] = [
    "prompt_tokens",
    "completion_tokens",
    "cache_read_tokens",
    "cache_creation_tokens",
];

/// Fold a `session.get_transcript` record into the `--json` document (#8155).
///
/// Why: the `--legacy-in-process` report carries `transcript`, `usage` and
/// `cost_usd`; the daemon path printed only the session snapshot, so a caller
/// had no per-run cost without falling back to the legacy path.
/// What: adds `transcript` (the record's turns), `turns` (their count),
/// `usage` (the four token counts, the legacy report's shape) and `cost_usd`
/// (`null` when unpriced), and (#12518) `request_overrides`. `snapshot` keys
/// are otherwise left untouched; a
/// non-object `snapshot` is left as it is. (#13775) When the record says that the
/// token totals are unknown, which (#14139) a run in any mode can be, the four
/// counts are `null`, and so are those of each turn that reported none.
/// (#14139) A cache total is `null` unless every turn reports a cache count
/// above 0 for it.
/// Test: `cli::run_task::tests::run_record_merges_the_legacy_report_keys`,
/// `cli::run_task::tests::an_unknown_total_is_merged_as_null`,
/// `cli::run_task::tests::a_cache_total_with_a_zero_count_is_merged_as_null`,
/// `tests/cli_e2e.rs::run_task_json_carries_turns_usage_cost_and_transcript`.
fn merge_run_record(snapshot: &mut serde_json::Value, record: &serde_json::Value) {
    let Some(doc) = snapshot.as_object_mut() else {
        return;
    };
    let mut turns = record
        .get("turns")
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
    let count = turns.as_array().map_or(0, Vec::len);
    let usage = &record["usage"];
    let tokens_unknown = record["tokens_unknown"] == true;
    if tokens_unknown {
        let usages = turns.as_array_mut().into_iter().flatten();
        for usage in usages.filter_map(|turn| turn.get_mut("usage")) {
            if usage["prompt_tokens"] == 0 && usage["completion_tokens"] == 0 {
                for name in TOKEN_COUNTS {
                    usage[name] = serde_json::Value::Null;
                }
            }
        }
    }
    // #14139: the shared usage type stores a missing cache count as 0, so a
    // cache total with a 0 in it is unknown.
    let reported = |name: &str| {
        let mut counts = turns.as_array().into_iter().flatten();
        usage[name].as_u64().is_some_and(|n| n > 0)
            && counts.all(|turn| turn["usage"][name].as_u64().is_some_and(|n| n > 0))
    };
    let totals: serde_json::Map<String, serde_json::Value> = TOKEN_COUNTS
        .into_iter()
        .map(|name| {
            let known = !tokens_unknown && (!name.starts_with("cache_") || reported(name));
            let total = known.then(|| usage[name].as_u64().unwrap_or(0));
            (name.to_string(), json!(total))
        })
        .collect();
    doc.insert("transcript".to_string(), turns);
    doc.insert("turns".to_string(), json!(count));
    doc.insert("usage".to_string(), totals.into());
    doc.insert("cost_usd".to_string(), record["cost_usd"].clone());
    // #12518: the daemon's effective overrides and dropped forced markers.
    doc.insert(
        "request_overrides".to_string(),
        record["request_overrides"].clone(),
    );
}

/// Add `--coder-mode` to a `task.run` body as `coder_mode` (#14138); `null`
/// when absent. The daemon validates the value.
///
/// Test: `cli::run_task::tests::run_params_carry_coder_mode`.
fn with_coder_mode(mut params: serde_json::Value, coder_mode: Option<String>) -> serde_json::Value {
    params["coder_mode"] = json!(coder_mode);
    params
}

/// Build the `task.run` request body this subcommand sends.
///
/// Why: extracted from [`run`] so the wire shape is assertable without
/// spawning a daemon — [`run`] itself is only reachable through a real
/// subprocess, which is why `no_delegate` could otherwise silently stop
/// reaching the daemon with no test noticing (#8031).
/// What: one JSON object; every optional value is serialised as `null` when
/// absent, which `TaskRunRequestParams`'s `#[serde(default)]` fields accept.
/// Test: `cli::run_task::tests::run_params_carry_no_delegate`,
/// `cli::run_task::tests::run_params_carry_managed_session_id`.
#[allow(clippy::too_many_arguments)]
fn build_run_params(
    agent: &str,
    task: &str,
    engineer_model: Option<String>,
    mode: Option<String>,
    timeout_seconds: Option<u64>,
    no_delegate: bool,
    pm_model: Option<String>,
    max_turns: Option<u32>,
    managed_session_id: Option<String>,
    providers: RunProviders,
) -> serde_json::Value {
    json!({
        "task_description": task,
        "agent_name": agent,
        "model_override": engineer_model,
        "mode": mode,
        "deadline_secs": timeout_seconds,
        // #8031: the daemon drops `delegate_to_agent` for this run.
        "no_delegate": no_delegate,
        // #8030/#8128: already through their flag-then-env tiers in `run`.
        "pm_model": pm_model,
        "max_turns": max_turns,
        // #12518: the pane's tm-managed session id; `null` when not managed.
        "managed_session_id": managed_session_id,
        // #12518: the backend beside each model; `null` keeps slug routing.
        "pm_provider": providers.pm,
        "provider_override": providers.engineer,
    })
}

/// The `--pm-provider`/`--engineer-provider` pair for one run (#12518).
///
/// Why: each provider sits beside one model flag; bundling them keeps
/// [`run`]'s argument list from growing by two.
/// What: `None` means "route by the slug prefix", the pre-#12518 behaviour.
/// Test: `cli::run_task::tests::run_params_carry_providers`.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunProviders {
    /// Backend for the top-level agent's model.
    pub pm: Option<trusty_code::provider::RouteProvider>,
    /// Backend for the delegated engineer's model.
    pub engineer: Option<trusty_code::provider::RouteProvider>,
}

/// Read the pane's tm-managed session id (#12518) from the value of
/// `TM_MANAGED_SESSION_ID`.
///
/// Why: the env var belongs to this client process, not to the daemon (the
/// same rule as `TCODE_PM_MODEL`), so it is resolved here and sent as
/// `task.run`'s `managed_session_id`.
/// What: unset or blank is `None`; a non-UUID is an error before any daemon
/// call; a UUID is sent in its canonical form.
/// Test: `cli::run_task::tests::managed_session_id_is_read_from_the_env_value`,
/// `cli::run_task::tests::managed_session_id_rejects_a_malformed_env_value`.
fn managed_session_id_from_env_value(raw: Option<&str>) -> Result<Option<String>> {
    trusty_code::session::managed_id::managed_session_id_from_env_value(raw)
        .map_err(|e| anyhow::anyhow!("tcode run-task: {e}"))
}

/// The human-output line naming why a run failed, when it did.
///
/// Why (#12453): the human output said only `did not finish cleanly`; the
/// provider message that explains it never reached the terminal.
/// What: `error: <text>` from the run's `TaskResult.error`; `None` when the
/// result carries no error.
/// Test: `cli::run_task::tests::failure_line_shows_the_provider_error`.
fn failure_line(result: Option<&trusty_code::session::TaskResult>) -> Option<String> {
    let error = result?.error.as_deref()?;
    Some(format!("error: {error}"))
}

/// Fail when the daemon ran under a different id than the managed one sent
/// (#12518 rolling-deploy guard: an old daemon ignores the field).
/// Test: `cli::run_task::tests::run_task_fails_when_the_daemon_echoes_a_different_session_id`.
fn check_managed_echo(sent: Option<&str>, returned: &str) -> Result<()> {
    trusty_code::session::managed_id::check_managed_echo(sent, returned)
        .map_err(|e| anyhow::anyhow!("tcode run-task: {e}"))
}

#[cfg(test)]
mod tests {
    use super::{RunProviders, build_run_params, with_coder_mode};

    /// Why (#12453): a failed run must show the provider message in the
    /// human output, not only `did not finish cleanly`.
    /// What: a result carrying an error renders it; one without renders
    /// nothing.
    /// Test: this test.
    #[test]
    fn failure_line_shows_the_provider_error() {
        use trusty_code::session::{TaskResult, TaskResultStatus};
        let failed = TaskResult::new(TaskResultStatus::Failed).with_error(Some(
            "ValidationException: This model doesn't support the cachePoint field.".into(),
        ));
        assert_eq!(
            super::failure_line(Some(&failed)).as_deref(),
            Some("error: ValidationException: This model doesn't support the cachePoint field.")
        );
        assert_eq!(
            super::failure_line(Some(&TaskResult::new(TaskResultStatus::Success))),
            None
        );
        assert_eq!(super::failure_line(None), None);
    }

    /// `--no-delegate` reaches the `task.run` body, and its absence sends
    /// `false` rather than omitting the key (#8031).
    #[test]
    fn run_params_carry_no_delegate() {
        let on = build_run_params(
            "engineer",
            "do it",
            None,
            None,
            None,
            true,
            None,
            None,
            None,
            RunProviders::default(),
        );
        assert_eq!(on["no_delegate"], serde_json::json!(true));
        assert_eq!(on["agent_name"], serde_json::json!("engineer"));

        let off = build_run_params(
            "engineer",
            "do it",
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            RunProviders::default(),
        );
        assert_eq!(off["no_delegate"], serde_json::json!(false));
    }

    /// `--coder-mode` reaches the `task.run` body as `coder_mode`, and its
    /// absence sends `null` (#14138).
    #[test]
    fn run_params_carry_coder_mode() {
        let body = || {
            build_run_params(
                "pm",
                "do it",
                None,
                None,
                None,
                false,
                None,
                None,
                None,
                RunProviders::default(),
            )
        };
        let set = with_coder_mode(body(), Some("micro".to_string()));
        assert_eq!(set["coder_mode"], serde_json::json!("micro"));
        assert_eq!(set["agent_name"], serde_json::json!("pm"));
        let unset = with_coder_mode(body(), None);
        assert_eq!(unset["coder_mode"], serde_json::Value::Null);
    }

    /// `--pm-model` and `--max-turns` reach the `task.run` body, and their
    /// absence sends an explicit `null` the daemon's `#[serde(default)]`
    /// accepts (#8030, #8128).
    ///
    /// Why: `run` is only reachable through a real subprocess, so without
    /// this the two params could silently stop reaching the daemon — the
    /// exact gap `run_params_carry_no_delegate` was written to close.
    /// What: asserts both keys present-and-typed when set, and `null` when
    /// absent.
    /// Test: this test.
    #[test]
    fn run_params_carry_pm_model_and_max_turns() {
        let set = build_run_params(
            "pm",
            "do it",
            None,
            None,
            None,
            false,
            Some("opus".to_string()),
            Some(24),
            None,
            RunProviders::default(),
        );
        assert_eq!(set["pm_model"], serde_json::json!("opus"));
        assert_eq!(set["max_turns"], serde_json::json!(24));

        let unset = build_run_params(
            "pm",
            "do it",
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            RunProviders::default(),
        );
        assert_eq!(unset["pm_model"], serde_json::Value::Null);
        assert_eq!(unset["max_turns"], serde_json::Value::Null);
    }

    /// #12518: `--pm-provider`/`--engineer-provider` reach the `task.run`
    /// body as provider names; absent sends `null`.
    /// Test: this test.
    #[test]
    fn run_params_carry_providers() {
        use trusty_code::provider::RouteProvider;
        let providers = RunProviders {
            pm: Some(RouteProvider::Bedrock),
            engineer: Some(RouteProvider::OpenRouter),
        };
        let set = build_run_params(
            "pm", "do it", None, None, None, false, None, None, None, providers,
        );
        assert_eq!(set["pm_provider"], serde_json::json!("bedrock"));
        assert_eq!(set["provider_override"], serde_json::json!("openrouter"));
        let unset = build_run_params(
            "pm",
            "do it",
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            RunProviders::default(),
        );
        assert_eq!(unset["pm_provider"], serde_json::Value::Null);
        assert_eq!(unset["provider_override"], serde_json::Value::Null);
    }

    /// #8155: the merged document carries the legacy report's keys, keeps the
    /// snapshot's own, and passes a `null` cost through rather than inventing
    /// one.
    /// Test: this test.
    #[test]
    fn run_record_merges_the_legacy_report_keys() {
        let mut doc = serde_json::json!({"id": "s-1", "status": "finished"});
        let record = serde_json::json!({
            "turns": [{"role": "pm"}, {"role": "engineer"}],
            "usage": {"prompt_tokens": 40, "completion_tokens": 10,
                      "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": null},
            "cost_usd": null,
        });
        super::merge_run_record(&mut doc, &record);
        assert_eq!(doc["status"], "finished");
        assert_eq!(doc["turns"], 2);
        assert_eq!(doc["transcript"][1]["role"], "engineer");
        assert_eq!(doc["usage"]["prompt_tokens"], 40);
        assert_eq!(doc["usage"]["completion_tokens"], 10);
        assert!(doc.get("cost_usd").is_some_and(serde_json::Value::is_null));
    }

    /// #13775: a total the record calls unknown is `null` in the document, and
    /// so are the counts of the call that reported none.
    /// Test: this test.
    #[test]
    fn an_unknown_total_is_merged_as_null() {
        let silent = serde_json::json!({"prompt_tokens": 0, "completion_tokens": 0,
            "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": null});
        // #14139: cache counts above 0, since a cache 0 is unknown on its own.
        let counted = serde_json::json!({"prompt_tokens": 40, "completion_tokens": 10,
            "cache_read_tokens": 5, "cache_creation_tokens": 2, "cost_usd": null});
        let mut record = serde_json::json!({
            "turns": [{"role": "pm", "usage": counted.clone()}, {"role": "pm", "usage": silent}],
            "usage": counted,
            "cost_usd": null,
            "tokens_unknown": true,
        });
        let counts = [
            "prompt_tokens",
            "completion_tokens",
            "cache_read_tokens",
            "cache_creation_tokens",
        ];
        let mut doc = serde_json::json!({"mode": "micro"});
        super::merge_run_record(&mut doc, &record);
        assert!(doc["cost_usd"].is_null(), "{doc}");
        for count in counts {
            assert!(doc["usage"][count].is_null(), "{count}: {doc}");
            let turns = &doc["transcript"];
            assert!(turns[1]["usage"][count].is_null(), "{count}: {doc}");
            assert!(turns[0]["usage"][count].is_number(), "{count}: {doc}");
        }

        // Control: without the flag every count stays a number. #14139: with
        // the flag gone both calls are counted ones.
        record["tokens_unknown"] = serde_json::json!(false);
        record["turns"][1]["usage"] = record["usage"].clone();
        let mut doc = serde_json::json!({"mode": "micro"});
        super::merge_run_record(&mut doc, &record);
        for count in counts {
            assert!(doc["usage"][count].is_number(), "{count}: {doc}");
            let turns = &doc["transcript"];
            assert!(turns[1]["usage"][count].is_number(), "{count}: {doc}");
        }
    }

    /// #14139: a cache total with a counted call that reports 0 for it is
    /// `null`, because the shared usage type stores a missing count as 0; a
    /// total every call reported is a number.
    /// Test: this test.
    #[test]
    fn a_cache_total_with_a_zero_count_is_merged_as_null() {
        let cached = serde_json::json!({"prompt_tokens": 40, "completion_tokens": 10,
            "cache_read_tokens": 30, "cache_creation_tokens": 0, "cost_usd": null});
        let record = serde_json::json!({
            "turns": [{"role": "pm", "usage": cached.clone()}, {"role": "pm", "usage": cached}],
            "usage": {"prompt_tokens": 80, "completion_tokens": 20,
                      "cache_read_tokens": 60, "cache_creation_tokens": 0, "cost_usd": null},
            "cost_usd": null,
        });
        let mut doc = serde_json::json!({"mode": "normal"});
        super::merge_run_record(&mut doc, &record);
        assert_eq!(doc["usage"]["prompt_tokens"], 80, "{doc}");
        assert_eq!(doc["usage"]["cache_read_tokens"], 60, "{doc}");
        assert!(doc["usage"]["cache_creation_tokens"].is_null(), "{doc}");
    }

    /// #12518 managed id, as tm exports it.
    const MANAGED_ID: &str = "3d2c1b0a-9f8e-4d7c-8b6a-5f4e3d2c1b0a";

    /// #12518: a set `TM_MANAGED_SESSION_ID` is sent; unset or blank sends none.
    /// Test: this test.
    #[test]
    fn managed_session_id_is_read_from_the_env_value() {
        let got = super::managed_session_id_from_env_value(Some(MANAGED_ID))
            .expect("a UUID env value must parse");
        assert_eq!(got.as_deref(), Some(MANAGED_ID));
        let unset = super::managed_session_id_from_env_value(None).expect("unset is fine");
        assert_eq!(unset, None);
        let blank = super::managed_session_id_from_env_value(Some("  ")).expect("blank is fine");
        assert_eq!(blank, None);
    }

    /// #12518: the managed id reaches the `task.run` body; absent sends `null`.
    /// Test: this test.
    #[test]
    fn run_params_carry_managed_session_id() {
        let set = super::build_run_params(
            "pm",
            "do it",
            None,
            None,
            None,
            false,
            None,
            None,
            Some(MANAGED_ID.to_string()),
            RunProviders::default(),
        );
        assert_eq!(set["managed_session_id"], serde_json::json!(MANAGED_ID));
        let unset = super::build_run_params(
            "pm",
            "do it",
            None,
            None,
            None,
            false,
            None,
            None,
            None,
            RunProviders::default(),
        );
        assert_eq!(unset["managed_session_id"], serde_json::Value::Null);
    }

    /// #12518: a malformed `TM_MANAGED_SESSION_ID` fails before any daemon call.
    /// Test: this test.
    #[test]
    fn managed_session_id_rejects_a_malformed_env_value() {
        assert!(super::managed_session_id_from_env_value(Some("pane-7")).is_err());
    }

    /// #12518 rolling-deploy guard: an old daemon that ignores the field mints
    /// a different id, and the client must fail rather than run under it.
    /// Test: this test.
    #[test]
    fn run_task_fails_when_the_daemon_echoes_a_different_session_id() {
        let other = "11111111-2222-4333-8444-555555555555";
        let err = super::check_managed_echo(Some(MANAGED_ID), other)
            .expect_err("a different echoed id must fail");
        assert!(err.to_string().contains("TM_MANAGED_SESSION_ID"), "{err}");
        assert!(super::check_managed_echo(Some(MANAGED_ID), MANAGED_ID).is_ok());
        assert!(super::check_managed_echo(None, other).is_ok());
    }
}
