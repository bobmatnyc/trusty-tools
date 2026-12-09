//! Unit tests for the `probe_http` HTTP `/health` transport (#4246).
//!
//! Why: kept in a sibling file so `probe_http.rs` stays under the 500-SLOC
//! production cap (CLAUDE.md / `scripts/check_line_cap.sh`) — mirrors the
//! `verify_tail.rs` / `verify_tail_tests.rs` and `install.rs` /
//! `install_tests.rs` splits.
//!
//! These are the tests that PROVE #4246 is fixed rather than moved. Before this
//! module, `probe_member_health`'s launchd arm was never executed by any test in
//! a crate with 483 green ones, and two of those tests actively asserted the bug
//! was correct behaviour.
//!
//! Test: `cargo test -p trusty-installer` runs everything here.

use super::*;
use crate::commands::test_support::{dead_addr, stub_hang, stub_once, ENV_TEST_LOCK};

/// The status line for a plain 200.
const OK_LINE: &str = "HTTP/1.1 200 OK";

// ── The six REAL `/health` payloads ─────────────────────────────────────────
//
// Captured verbatim off a live stack (`curl --noproxy '*'
// http://127.0.0.1:<port>/health`) while `tctl status` was reporting every one
// of these daemons as `down`. They are the ground truth this fix is measured
// against: any classifier that reads ANY of them as `down` has reproduced #4246.

/// trusty-memory, port 7070 — carries the `daemon_state` readiness sub-field.
const REAL_MEMORY: &str = r#"{"status":"ok","version":"0.21.0","rss_mb":3255,"disk_bytes":288721838,"cpu_pct":0.027932314,"uptime_secs":241434,"addr":"127.0.0.1:7070","open_fds":55,"fd_soft_limit":8192,"daemon_state":"ready"}"#;

/// trusty-console, port 7788 — the minimal shared-handler envelope.
const REAL_CONSOLE: &str = r#"{"status":"ok","version":"0.4.0"}"#;

/// trusty-search (on 7878 when captured; socket-only since #9214) — carries the
/// `embedder` readiness sub-field, and is
/// the daemon whose exit-0 CLI payload (`{"daemon":"running",…}`, no `status`
/// key) the old `classify_health_json` read as `down`.
const REAL_SEARCH: &str = r#"{"status":"ok","version":"0.39.0","indexes":11,"uptime_secs":164212,"embedder":"ready","embedder_recent_timeout_count":0,"rss_mb":779,"rss_limit_mb":16384,"disk_bytes":719841751,"cpu_pct":4.8715587,"embedder_info":{"dimension":384,"provider":"MPS","quantized":false,"model":"all-MiniLM-L6-v2","backend":"python"},"background_reindex_queue_depth":0,"update_available":"0.39.1","indexes_kg_disabled":0,"indexes_vector_disabled":0,"embedder_bootstrap":"ready"}"#;

/// trusty-analyze, port 7879 — the daemon that answers 503 when search is down.
const REAL_ANALYZE: &str = r#"{"status":"ok","version":"0.7.4","search_reachable":true}"#;

/// trusty-mpm, port 7880 — the only payload with NO `version` field.
const REAL_MPM: &str = r#"{"status":"ok","catalog_stale":true,"catalog_unknown":false,"catalog_changes":["agent dart-engineer: new"],"supervised":false}"#;

/// A real `result` half of a UDS health frame, captured from trusty-review
/// before #6290 retired its daemon.
///
/// It outlived the daemon that produced it because what it proves is about the
/// BODY, not the sender: this is the richest health envelope any member has
/// emitted — nested `deps`, an `inference` field, a `dry_run` flag — and
/// `probe_uds_reads_the_health_envelope_off_a_result_frame` uses it to show the
/// frame reader survives all of that. It is no longer in `real_payloads()`,
/// because trusty-review no longer answers a health probe at all.
const REAL_REVIEW: &str = r#"{"status":"ok","version":"0.10.1","dry_run":true,"reviewer_model":"us.anthropic.claude-sonnet-4-6","inference":"ok","deps":{"trusty_search":{"required":true,"reachable":true,"state":"ok"}}}"#;

/// Every real payload, paired with the daemon it came from.
fn real_payloads() -> Vec<(&'static str, &'static str)> {
    vec![
        ("trusty-memory", REAL_MEMORY),
        ("trusty-console", REAL_CONSOLE),
        ("trusty-search", REAL_SEARCH),
        ("trusty-analyze", REAL_ANALYZE),
        ("trusty-mpm", REAL_MPM),
    ]
}

// ── The ground-truth table ──────────────────────────────────────────────────

/// Why: THE #4246 acceptance test. Six daemons answering `/health` with
/// `status:"ok"` were all reported `down`; classifying any of their REAL payloads
/// as `down` means the bug is back. Also asserts the negative that matters
/// operationally: none of them may be `is_confirmed_down`, because that is what
/// authorises `launchctl kickstart -k`.
/// What: table over the six verbatim payloads at HTTP 200; asserts each is
/// `Serving`, renders `healthy`, and is not confirmed-down.
/// Test: This is the test.
#[test]
fn real_daemon_payloads_are_never_down() {
    for (daemon, body) in real_payloads() {
        let outcome = classify_response(200, body.as_bytes());
        assert!(
            matches!(outcome, ProbeOutcome::Serving { .. }),
            "{daemon}'s real /health payload must classify as Serving, got {outcome:?}"
        );
        assert_eq!(
            outcome.health_string(),
            "healthy",
            "{daemon} must render `healthy`, not `down`"
        );
        assert!(
            !outcome.is_confirmed_down(),
            "{daemon} must never authorise a kickstart"
        );
    }
}

/// Why: the `version` column of `tctl status` / the verify rows reads the
/// envelope's version, and trusty-mpm's payload has none — an absent version must
/// be `None`, never a reason to downgrade the health verdict (that conflation is
/// the version-skew trap deliberately left out of #4246's scope).
/// What: asserts search reports its version and mpm reports `None`, both still
/// `Serving`.
/// Test: This is the test.
#[test]
fn missing_version_does_not_degrade_the_verdict() {
    let search = classify_response(200, REAL_SEARCH.as_bytes());
    assert_eq!(
        search,
        ProbeOutcome::Serving {
            status: "ok".to_owned(),
            version: Some("0.39.0".to_owned()),
        }
    );
    let mpm = classify_response(200, REAL_MPM.as_bytes());
    assert_eq!(
        mpm,
        ProbeOutcome::Serving {
            status: "ok".to_owned(),
            version: None,
        }
    );
}

// ── Body-over-status-code classification ────────────────────────────────────

/// Why: trusty-analyze answers **HTTP 503** with `status:"degraded"` when
/// trusty-search is unreachable (`service/routes.rs`), while trusty-review
/// answers **200** with the same `degraded` for the identical condition. A
/// 2xx-only liveness check (`ensure::daemon::health_ok`, which this module
/// deliberately does NOT reuse) reads one as degraded and the other as `down` —
/// and pre-gate would have kickstarted analyze every time search was slow. Prove
/// the transport accepts the non-2xx and reads the body.
/// What: a stub answering `503` + `{"status":"degraded",…}` must yield
/// `Serving{degraded}`, render `stale` (which `VerifyTailReport::build`
/// tolerates), and NOT be confirmed-down.
/// Test: This is the test.
#[tokio::test]
async fn probe_accepts_503_degraded() {
    let addr = stub_once(
        "HTTP/1.1 503 Service Unavailable",
        r#"{"status":"degraded","version":"0.7.4","search_reachable":false}"#,
    )
    .await;
    let client = build_probe_client().expect("probe client builds");
    let outcome = probe_bases(&client, Some(format!("http://{addr}")), None).await;

    assert_eq!(
        outcome,
        ProbeOutcome::Serving {
            status: "degraded".to_owned(),
            version: Some("0.7.4".to_owned()),
        },
        "503 with a usable envelope must read `degraded`, never `down`"
    );
    assert_eq!(outcome.health_string(), "stale");
    assert!(
        !outcome.is_confirmed_down(),
        "a degraded-but-answering daemon must never be kickstarted"
    );
}

/// Why: the envelope check is what stops a stale `http_addr` (or a squatter on a
/// documented default port — the #3364 collision class) reading as a healthy
/// trusty daemon. It must also NOT be treated as a down observation: something
/// IS listening, so restarting the member is a guess, not a repair.
/// What: a stub answering 200 + `{"hello":"world"}` must yield `BadEnvelope`,
/// must not render `healthy`, and must not be confirmed-down.
/// Test: This is the test.
#[tokio::test]
async fn probe_rejects_non_trusty_envelope() {
    let addr = stub_once(OK_LINE, r#"{"hello":"world"}"#).await;
    let client = build_probe_client().expect("probe client builds");
    let outcome = probe_bases(&client, Some(format!("http://{addr}")), None).await;

    assert!(
        matches!(outcome, ProbeOutcome::BadEnvelope { .. }),
        "a body with no string `status` is not a trusty health envelope, got {outcome:?}"
    );
    assert_ne!(outcome.health_string(), "healthy");
    assert!(
        !outcome.is_confirmed_down(),
        "a schema/envelope problem must NEVER authorise a kickstart — that is the \
         #4246 regression, in which an unimplemented contract looked like a dead process"
    );
}

/// Why: when a non-2xx body is ALSO unusable, the status code is the most
/// informative thing available and must survive into the outcome for diagnosis —
/// but still without becoming a confirmed-down.
/// What: `classify_response(500, "<html>…")` → `HttpError { status: 500 }`;
/// `classify_response(200, "<html>…")` → `BadEnvelope`.
/// Test: This is the test.
#[test]
fn classify_response_prefers_status_code_for_unusable_5xx() {
    let five = classify_response(500, b"<html>Bad Gateway</html>");
    assert_eq!(five, ProbeOutcome::HttpError { status: 500 });
    assert!(!five.is_confirmed_down());

    let two = classify_response(200, b"<html>squatter</html>");
    assert!(matches!(two, ProbeOutcome::BadEnvelope { .. }));
}

/// Why: the `BadEnvelope` sample exists to make a misconfiguration diagnosable,
/// not to paste a megabyte of a squatter's HTML into a status row.
/// What: a body far longer than the sample bound is truncated to it.
/// Test: This is the test.
#[test]
fn bad_envelope_sample_is_bounded() {
    let long = "x".repeat(10_000);
    let ProbeOutcome::BadEnvelope { got } = classify_response(200, long.as_bytes()) else {
        panic!("a long non-JSON body must be a BadEnvelope");
    };
    assert_eq!(got.chars().count(), ENVELOPE_SAMPLE_LEN);
}

// ── Readiness sub-fields ────────────────────────────────────────────────────

/// Why: `/health` returning 200 `{"status":"ok"}` does not mean the daemon can
/// serve — trusty-memory reports `daemon_state:"warming"` and trusty-search
/// reports `embedder:"initializing"`/`"stalled"`/`"error"` alongside a cheerful
/// `status:"ok"`. Reporting such a daemon fully serving hides a real capability
/// gap; reporting it `down` would be worse (it IS up, and a kickstart would only
/// restart the warm-up). `degraded` is the honest middle.
/// What: table over the readiness sub-fields and states; a non-ready value
/// degrades an `ok` envelope, `ready`/`ok` leaves it alone, a non-string
/// sub-field is ignored, and an already-degraded verdict is never upgraded.
/// Test: This is the test.
#[test]
fn warming_daemon_is_degraded_not_serving() {
    for key in ["daemon_state", "embedder", "embedder_status"] {
        for state in ["warming", "initializing", "stalled", "error"] {
            let v = serde_json::json!({ "status": "ok", key: state });
            assert_eq!(
                effective_status(&v),
                "degraded",
                "`{key}: {state}` must degrade an `ok` envelope"
            );
        }
        for state in ["ready", "ok", "OK"] {
            let v = serde_json::json!({ "status": "ok", key: state });
            assert_eq!(
                effective_status(&v),
                "ok",
                "`{key}: {state}` must leave a serving verdict alone"
            );
        }
    }

    // A non-string sub-field carries no readiness signal; it must be ignored.
    let obj = serde_json::json!({ "status": "ok", "embedder": { "model": "mini" } });
    assert_eq!(effective_status(&obj), "ok");

    // An already-degraded envelope is never upgraded by a ready sub-field.
    let already = serde_json::json!({ "status": "degraded", "daemon_state": "ready" });
    assert_eq!(effective_status(&already), "degraded");
}

/// Why: trusty-mpm reports `status: "degraded"` while trusty-memory or
/// trusty-search is down, but `alive: true` says the member itself is up; `tctl
/// up` must not restart it for another daemon's outage.
/// Test: This is the test.
#[test]
fn alive_degraded_member_reads_ok() {
    let mpm = serde_json::json!({ "status": "degraded", "alive": true });
    assert_eq!(effective_status(&mpm), "ok");
    assert_eq!(
        classify_status(&effective_status(&mpm)),
        MemberHealth::HealthyVersionOk
    );
    // Without `alive`, or with `alive: false`, degraded stays degraded.
    let plain = serde_json::json!({ "status": "degraded" });
    assert_eq!(effective_status(&plain), "degraded");
    let dead = serde_json::json!({ "status": "degraded", "alive": false });
    assert_eq!(effective_status(&dead), "degraded");
    // A readiness gap still degrades an alive member.
    let warming = serde_json::json!({ "status": "degraded", "alive": true, "embedder": "stalled" });
    assert_eq!(effective_status(&warming), "degraded");
}

// ── The dual-resolution precedence rule ─────────────────────────────────────

/// Why: THE rule that stops the fix re-shipping the bug. trusty-memory port-walks
/// `7070..=7079`, so a daemon that found 7070 taken and bound 7071 has a
/// `Serving` `http_addr` leg and a `Refused` fixed-port leg *while being
/// perfectly healthy*. Treating that refusal as authoritative would hard-restart
/// it. This test drives BOTH legs over the real HTTP transport — a live stub on
/// the recorded address, a genuinely-refusing address on the documented port.
/// What: asserts the reconciled verdict is `Serving`, renders `healthy`, and —
/// the operationally load-bearing part — is NOT confirmed-down, so
/// `needs_kickstart` cannot fire.
/// Test: This is the test.
#[tokio::test]
async fn probe_port_walked_daemon_is_healthy() {
    let walked = stub_once(OK_LINE, r#"{"status":"ok","version":"0.21.0"}"#).await;
    let documented = dead_addr();
    let client = build_probe_client().expect("probe client builds");

    let outcome = probe_bases(
        &client,
        Some(format!("http://{walked}")),
        Some(format!("http://{documented}")),
    )
    .await;

    assert!(
        matches!(outcome, ProbeOutcome::Serving { .. }),
        "a port-walked daemon is healthy; got {outcome:?}"
    );
    assert_eq!(outcome.health_string(), "healthy");
    assert!(
        !outcome.is_confirmed_down(),
        "a Refused on the documented-port leg must NEVER feed needs_kickstart \
         while the other leg is Serving — that would kickstart a healthy daemon"
    );
}

/// Why: pins the precedence rule as a pure function so the postconditions in
/// `reconcile`'s doc are executable, in both leg orders (a `min_by_key` that
/// happened to favour the first element would pass one order and fail the other).
/// What: `Serving` beats `Refused`/`Timeout` regardless of position; a healthy
/// `Serving` beats a degraded one.
/// Test: This is the test.
#[test]
fn reconcile_serving_leg_beats_refused_leg() {
    let serving = ProbeOutcome::Serving {
        status: "ok".to_owned(),
        version: None,
    };
    for other in [ProbeOutcome::Refused, ProbeOutcome::Timeout] {
        assert_eq!(
            reconcile(vec![serving.clone(), other.clone()]),
            serving,
            "serving-first must win"
        );
        assert_eq!(
            reconcile(vec![other, serving.clone()]),
            serving,
            "serving-second must win too"
        );
    }

    let degraded = ProbeOutcome::Serving {
        status: "degraded".to_owned(),
        version: None,
    };
    assert_eq!(
        reconcile(vec![degraded.clone(), serving.clone()]),
        serving,
        "a fully-serving leg outranks a degraded one"
    );
    assert!(!reconcile(vec![degraded, ProbeOutcome::Refused]).is_confirmed_down());
}

/// Why: `something answered, but with garbage` still means a process is
/// listening, so it must outrank the other leg's refusal — restarting on it would
/// be a guess, and (for a squatter on a documented default port) would restart
/// the wrong member's neighbour for no reason.
/// What: `BadEnvelope` and `HttpError` both beat `Refused`, and neither is
/// confirmed-down.
/// Test: This is the test.
#[test]
fn reconcile_answered_leg_beats_refused_leg() {
    for answered in [
        ProbeOutcome::BadEnvelope {
            got: "squatter".to_owned(),
        },
        ProbeOutcome::HttpError { status: 500 },
    ] {
        let verdict = reconcile(vec![ProbeOutcome::Refused, answered.clone()]);
        assert_eq!(verdict, answered);
        assert!(
            !verdict.is_confirmed_down(),
            "an answering leg must suppress the other leg's confirmed-down"
        );
    }
}

/// Why: the mirror safety property — the fix must not become "never repair
/// anything". When NO leg saw a peer at all, the verdict must stay a
/// confirmed-down so `verify_tail` still kickstarts a genuinely dead daemon (the
/// #2498 failure signature the machinery exists for).
/// What: all-refused and refused+timeout both stay confirmed-down; an empty leg
/// set is `NoAddress` and is NOT confirmed-down (nothing was observed).
/// Test: This is the test.
#[test]
fn reconcile_all_refused_stays_refused() {
    assert_eq!(
        reconcile(vec![ProbeOutcome::Refused, ProbeOutcome::Refused]),
        ProbeOutcome::Refused
    );
    assert!(reconcile(vec![ProbeOutcome::Refused, ProbeOutcome::Timeout]).is_confirmed_down());
    assert_eq!(reconcile(Vec::new()), ProbeOutcome::NoAddress);
    assert!(!ProbeOutcome::NoAddress.is_confirmed_down());
}

// ── The failure taxonomy ────────────────────────────────────────────────────

/// Why: THE reason `ProbeOutcome` exists. Before #4246 every one of these four
/// situations was literally the string `"down"`, and `launchctl kickstart -k`
/// fired on all of them — so an unimplemented CLI contract was indistinguishable
/// from a dead process. Each must now be its OWN variant, and only the two
/// transport-level ones may authorise a repair.
/// What: table over a refusing address, a 500 with an unusable body, a 200 with a
/// non-JSON body, and a peer that accepts then goes silent; asserts four distinct
/// variants and the correct confirmed-down flag for each.
/// Test: This is the test.
#[tokio::test]
async fn probe_distinguishes_failure_causes() {
    // Bounds well under the production 5s so the Timeout case stays cheap, but
    // with the CONNECT bound deliberately an order of magnitude SHORTER than the
    // whole-request bound. That ordering is load-bearing for what the `silent`
    // case below proves: the peer completes the TCP handshake and then goes
    // quiet, so the deadline that must fire is the REQUEST one, reached while
    // waiting to READ. The previous bounds were inverted (connect 500ms >
    // request 400ms), which made the connect bound unreachable dead config and
    // left the case unable to distinguish a read timeout from a connect timeout
    // — the two are indistinguishable downstream, because
    // `classify_transport_error` tests `is_timeout()` before `is_connect()` and
    // hyper-util reports a connect timeout as `io::ErrorKind::TimedOut`, so both
    // land on `Timeout`. A loopback connect completes in microseconds, so 250ms
    // is ~1000x headroom while 2s leaves the read path an 8x margin over it.
    // `build_probe_client_with` keeps proxies disabled.
    let client = build_probe_client_with(Duration::from_millis(250), Duration::from_secs(2))
        .expect("probe client builds");

    let refused = dead_addr();
    let five_hundred = stub_once("HTTP/1.1 500 Internal Server Error", r#"{"error":"boom"}"#).await;
    let garbage = stub_once(OK_LINE, "not json at all").await;
    let silent = stub_hang().await;

    let cases: Vec<(&str, String, ProbeOutcome, bool)> = vec![
        (
            "nothing listening",
            refused,
            ProbeOutcome::Refused,
            true, // a genuine TCP observation — may repair
        ),
        (
            "answered 500 with an unusable body",
            five_hundred,
            ProbeOutcome::HttpError { status: 500 },
            false,
        ),
        (
            "answered 200 with a non-JSON body",
            garbage,
            ProbeOutcome::BadEnvelope {
                got: "not json at all".to_owned(),
            },
            false,
        ),
        (
            "accepted then never answered",
            silent,
            ProbeOutcome::Timeout,
            true, // a wedged daemon is not serving — may repair
        ),
    ];

    for (label, addr, want, confirmed_down) in cases {
        let got = probe_bases(&client, Some(format!("http://{addr}")), None).await;
        assert_eq!(got, want, "case `{label}` classified wrongly");
        assert_eq!(
            got.is_confirmed_down(),
            confirmed_down,
            "case `{label}`: wrong kickstart authorisation"
        );
    }
}

// ── Proxy immunity ──────────────────────────────────────────────────────────

/// Child-mode marker for [`probe_ignores_http_proxy_env`] (#9613).
const PROXY_CHILD_ENV: &str = "TCTL_PROBE_PROXY_CHILD";

/// Re-runs [`probe_ignores_http_proxy_env`] alone in a child test process with
/// `HTTP_PROXY` set to [`dead_addr`], and panics unless exactly one test ran
/// and passed (#9613).
///
/// Why: `HTTP_PROXY` is process-global. Exported in the shared test process, it
/// diverts every concurrent proxy-honouring client to the dead proxy.
/// What: runs `current_exe()` with `[<name>, --exact, --test-threads=1]`. A
/// filter that matches no test also exits 0, so the child's `1 passed` result
/// line is asserted as well.
/// Test: `probe_ignores_http_proxy_env`.
fn run_proxy_child() {
    let name = concat!(module_path!(), "::probe_ignores_http_proxy_env");
    // libtest test names omit the crate segment.
    let name = name.split_once("::").map_or(name, |(_, rest)| rest);
    let exe = std::env::current_exe().expect("resolve the current test binary");
    let output = std::process::Command::new(&exe)
        .args([name, "--exact", "--test-threads=1"])
        .env(PROXY_CHILD_ENV, "1")
        .env("HTTP_PROXY", format!("http://{}", dead_addr()))
        .output()
        .expect("re-run the test binary for the proxy child");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("test result: ok. 1 passed"),
        "proxy child `{name}` failed or ran no test ({}):\n--- stdout ---\n{stdout}\n\
         --- stderr ---\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
}

/// Why: proxy immunity is the single most load-bearing property of this module.
/// Since #4392 the `.no_proxy()` call lives in
/// `trusty_common::http_client::loopback_client_builder`, so this test now also
/// guards against a caller here being rewritten back onto a bare
/// `reqwest::Client::builder()`. reqwest 0.12
/// honours `HTTP_PROXY`/`http_proxy`/`ALL_PROXY` for `127.0.0.1` — hyper-util's
/// proxy matcher has no runtime loopback exemption — so a developer with a proxy
/// exported reproduces the identical #4246 false `down` through the NEW
/// transport, and (pre-gate) gets every healthy daemon kickstarted.
///
/// This asserts BOTH halves, so it fails loudly if someone deletes the flag as
/// "hygiene": a client built WITHOUT it does not reach the stub under an exported
/// proxy, and the production client does.
/// What: re-runs this test binary filtered to this one test, with `HTTP_PROXY`
/// pointing at [`dead_addr`] in the child's environment only. The child probes a
/// live stub twice — once with a proxy-honouring client, once with
/// [`build_probe_client`]. The parent asserts the child ran exactly one test and
/// passed. #9613: an in-process `set_var` leaked the dead proxy into concurrent
/// tests whose clients honour it (`download::pinned::tests::a_set_installs_*`);
/// [`ENV_TEST_LOCK`] cannot help, since those tests never take it.
/// Test: This is the test.
///
/// If a future reqwest DOES exempt loopback from proxies, the first assertion
/// below becomes obsolete and should be deleted — but `.no_proxy()` itself must
/// stay, because the crate cannot pin every consumer's reqwest patch level.
#[tokio::test]
async fn probe_ignores_http_proxy_env() {
    if std::env::var_os(PROXY_CHILD_ENV).is_none() {
        run_proxy_child();
        return;
    }
    let addr = stub_once(OK_LINE, r#"{"status":"ok","version":"0.39.0"}"#).await;
    let base = format!("http://{addr}");

    // A proxy-honouring client reproduces the bug: loopback goes to the dead proxy.
    let leaky = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(500))
        .timeout(Duration::from_millis(500))
        .build()
        .expect("client builds");
    let leaked = probe_bases(&leaky, Some(base.clone()), None).await;

    // The production client must reach the stub regardless of the environment.
    let guarded = build_probe_client().expect("probe client builds");
    let guarded_outcome = probe_bases(&guarded, Some(base), None).await;

    assert!(
        !matches!(leaked, ProbeOutcome::Serving { .. }),
        "a client WITHOUT .no_proxy() is expected to be diverted through HTTP_PROXY \
         (this is the #4246 mechanism); got {leaked:?}"
    );
    assert!(
        matches!(guarded_outcome, ProbeOutcome::Serving { .. }),
        ".no_proxy() must make the probe immune to an exported HTTP_PROXY; got \
         {guarded_outcome:?}"
    );
}

// ── Resolution ──────────────────────────────────────────────────────────────

/// Why: the fixed-port leg is transcribed from
/// `docs/architecture/port-assignments.md`, which is the workspace's
/// single cross-cutting inventory and has already been the subject of three
/// collision incidents. Pin every value so a silent drift is a test failure
/// rather than a probe pointed at another daemon.
/// What: asserts the five remaining stable-set daemon ports and that a
/// non-member resolves to `None` (so no address is ever guessed).
/// Test: This is the test.
#[test]
fn fixed_ports_match_port_assignments_doc() {
    assert_eq!(fixed_port_for("trusty-console"), Some(7788));
    // #9214: trusty-search binds no TCP port; it is a UDS member now.
    assert_eq!(fixed_port_for("trusty-search"), None);
    // #6288 PR 1b: trusty-mpm is a UDS member; its 7880 bind is retiring.
    assert_eq!(fixed_port_for("trusty-mpm"), None);
    // Never guess: `tga` is not a daemon, and `trusty-installer` binds nothing.
    assert_eq!(fixed_port_for("tga"), None);
    assert_eq!(fixed_port_for("trusty-installer"), None);
    // tcode is not a stable-set member, and #6637 retired its 7882 bind: it
    // serves a Unix socket only. 7881 is free since #6288 — the mpm supervisor stopped
    // binding it and publishes its metrics to a file instead.
    assert!(!matches!(fixed_port_for("trusty-code"), Some(7882)));
}

/// REGRESSION (#6290): trusty-review must be probed by presence, and every
/// dialling resolver must refuse to answer for it.
///
/// Why: this is #4246's shape one step further on. Leaving a socket path behind
/// makes `tctl` dial a socket nothing binds; that leg answers `Refused`,
/// `Refused` is one of the two variants `is_confirmed_down` accepts, and
/// `verify_tail` turns a confirmed-down into `launchctl kickstart -k` — against
/// `com.trusty.review`, a label #6290 evicts. So the destructive repair would
/// fire, every install, on a tool that is working perfectly. A presence probe
/// can never produce either confirmed-down variant, which is the property the
/// last assertion pins.
/// What: asserts the three dialling resolvers are silent for trusty-review, and
/// that a real presence probe answers `Serving` with a version and is not
/// confirmed-down.
/// Test: This is the test.
#[test]
fn review_is_probed_by_presence_not_by_dialling() {
    assert!(
        super::presence_only("trusty-review"),
        "trusty-review runs per invocation and has nothing to dial"
    );
    assert_eq!(
        uds_socket_for("trusty-review"),
        None,
        "a socket path for trusty-review would be dialled, read Refused, and \
         kickstart a launchd label that no longer exists"
    );
    assert_eq!(fixed_port_for("trusty-review"), None);
    assert_eq!(
        super::uds_health_method("trusty-review"),
        None,
        "`review.health` went with the daemon that answered it"
    );

    // The live probe, against this workspace's own `tctl` binary — a binary that
    // exists on any machine running this test, so the assertion is about the
    // SHAPE of a presence answer rather than about trusty-review being
    // installed.
    let outcome = super::probe_presence("trusty-installer");
    match outcome {
        ProbeOutcome::Serving { status, version } => {
            assert_eq!(status, "ok");
            assert!(
                version.is_some(),
                "a presence probe must read the version off `--version`"
            );
        }
        ProbeOutcome::NotInstalled => {
            eprintln!("skip: trusty-installer is not on PATH in this environment");
        }
        other => panic!("a runnable binary must not probe as {other:?}"),
    }
    assert!(
        !super::probe_presence("trusty-installer").is_confirmed_down(),
        "a presence probe must NEVER be confirmed-down — that is what arms \
         `launchctl kickstart -k`"
    );
}

/// Why (#6290): a per-invocation member that is not installed is `NotInstalled`,
/// which renders `not_installed` and is not confirmed-down. Reporting `Refused`
/// would be both false — nothing was dialled — and dangerous.
/// What: probes a name no binary can have.
/// Test: This is the test.
#[test]
fn presence_probe_of_an_absent_binary_is_not_installed() {
    let outcome = super::probe_presence("trusty-review-does-not-exist-9f3a");
    assert_eq!(outcome, ProbeOutcome::NotInstalled);
    assert!(!outcome.is_confirmed_down());
}

/// Why: a status card that renders `trusty-review` where a version belongs is
/// worse than one that renders nothing — it looks like data.
/// What: the clap shape parses; a single-token line yields `None`.
/// Test: This is the test.
#[test]
fn version_line_parses_the_clap_shape() {
    assert_eq!(
        super::parse_version_line("trusty-review 0.24.1\n"),
        Some("0.24.1".to_owned())
    );
    assert_eq!(super::parse_version_line("trusty-review\n"), None);
    assert_eq!(super::parse_version_line(""), None);
}

/// REGRESSION (#6277): a member that serves a Unix socket must have NO fixed
/// port, and must resolve a socket instead.
///
/// Why: leaving a retired member's port behind would make `tctl` dial a port no
/// daemon binds. That leg answers `Refused`, `Refused` is one of the two
/// variants `is_confirmed_down` accepts, and `verify_tail` turns a
/// confirmed-down into `launchctl kickstart -k` — so every `tctl install` would
/// hard-restart a healthy daemon. That is #4246 verbatim, and it is why a
/// transport swap and its consumers have to land together.
/// What: asserts the two resolvers are mutually exclusive for each member that
/// has RETIRED HTTP, and that a member still on HTTP alone resolves no socket.
/// #9214: trusty-search, which served both transports during #6285's retire
/// window, joins the set once its daemon drops the `:7878` bind.
/// Test: This is the test.
#[test]
fn uds_members_have_no_fixed_port() {
    for binary in [
        "trusty-analyze",
        "trusty-memory",
        "trusty-search",
        "trusty-mpm",
    ] {
        assert_eq!(
            fixed_port_for(binary),
            None,
            "{binary} is a UDS member and must not resolve a TCP port — dialling \
             one reads Refused and kickstarts a healthy daemon (#4246)"
        );
        assert!(
            uds_socket_for(binary).is_some(),
            "{binary} must resolve a socket, or its probe has no transport at all"
        );
    }
    assert!(
        uds_socket_for("trusty-console").is_none(),
        "an HTTP-only member must not resolve a socket"
    );
}

/// REGRESSION (#6287): every member with a socket must also name a health
/// method.
///
/// Why: the method was one constant, `"review.health"`, while trusty-review was
/// the only UDS member. trusty-analyze answers `analyze.health`, so a second
/// member made that constant wrong for one of them — and a probe asking the
/// wrong method gets `method_not_found`, which `classify_rpc_response` reads as
/// a daemon answering badly rather than as a probe asking wrongly. The two match
/// arms have to cover the same set, and this is what says so.
/// What: for every binary `uds_socket_for` answers, `uds_health_method` answers
/// too, with a method under that binary's own domain prefix.
/// Test: This is the test.
#[test]
fn every_uds_member_has_a_health_method() {
    for binary in [
        "trusty-analyze",
        "trusty-memory",
        "trusty-search",
        "trusty-mpm",
    ] {
        let method = super::uds_health_method(binary)
            .unwrap_or_else(|| panic!("{binary} serves a socket but names no health method"));
        let domain = binary.trim_start_matches("trusty-");
        assert_eq!(
            method,
            format!("{domain}.health"),
            "a health method must sit under its own daemon's domain prefix"
        );
    }
    assert_eq!(
        super::uds_health_method("trusty-console"),
        None,
        "an HTTP-only member must not name a UDS method"
    );
}

/// Why: the socket path is a cross-crate contract — the daemon binds what
/// `trusty_common::daemon_socket_path` returns and this must dial the same
/// thing. Re-deriving it here (a literal, a different filename) is the drift
/// that produces a daemon that is up and a probe that says down.
/// What: asserts the resolver returns exactly the shared entry point's answer.
/// Test: This is the test.
#[test]
fn uds_socket_for_matches_the_shared_entry_point() {
    // Both sides read `TRUSTY_DATA_DIR_OVERRIDE`, which a sibling test sets and
    // clears. Without the lock the two calls straddle that window and disagree
    // about a path neither side got wrong — a pre-existing flake (~1 run in 8
    // on main) that the socket-binding tests below make more likely.
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for binary in [
        "trusty-analyze",
        "trusty-memory",
        "trusty-search",
        "trusty-mpm",
    ] {
        assert_eq!(
            uds_socket_for(binary),
            trusty_common::daemon_socket_path(binary).ok(),
            "{binary}'s probe must dial exactly what its daemon binds"
        );
    }
}

/// Why (#10042, ADR-0065 decision 2): the bus socket is named after the bus and
/// resolved through one `control_bus` helper. A `tctl` probe that spelled the
/// path itself would read a serving bus as down — the #4246 class.
/// What: `uds_socket_for("trusty-events")` is exactly `events_socket_path()`,
/// and the member resolves no TCP port.
/// Test: This is the test.
#[test]
fn uds_socket_for_resolves_the_events_bus_socket() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(
        uds_socket_for("trusty-events"),
        trusty_common::control_bus::events_socket_path().ok(),
        "tctl must dial exactly the socket trusty-events binds"
    );
    assert!(uds_socket_for("trusty-events").is_some());
    assert_eq!(
        fixed_port_for("trusty-events"),
        None,
        "the bus binds no TCP"
    );
}

/// Why (#10042): trusty-events names no health method. Asking it one would
/// answer `method_not_found`, which reads as a daemon answering badly, so its
/// probe is the one question it can answer: does the socket accept?
/// What: the bus is an accept-only member with no health method, and a bound
/// socket probes `Serving` with status `ok`.
/// Test: This is the test.
#[tokio::test]
async fn events_is_probed_by_accept_not_by_a_health_method() {
    assert!(super::accept_only_member("trusty-events"));
    assert!(!super::accept_only_member("trusty-memory"));
    assert_eq!(super::uds_health_method("trusty-events"), None);

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let socket = tmp.path().join("trusty-events.sock");
    let _listener = trusty_common::uds::bind_hardened(&socket).expect("bind");
    match super::probe_accept_only(&socket).await {
        ProbeOutcome::Serving { status, version } => {
            assert_eq!(status, "ok");
            assert_eq!(version, None, "a connect learns no version");
        }
        other => panic!("a bound socket must probe Serving, got {other:?}"),
    }
}

/// Why (#10042, fail-open check): a socket file left by a crashed daemon still
/// exists, so a probe that only looked for the file would call a dead bus
/// healthy.
/// What: a socket whose listener is gone probes `Refused`, renders `down`, and
/// is confirmed down. The bound fd stays open across the probe, as a child a
/// concurrent test forked would hold it (#12056).
/// Test: This is the test.
#[tokio::test]
async fn accept_probe_reports_a_stale_socket_as_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let socket = tmp.path().join("trusty-events.sock");
    // #12056: an inherited copy of a listening fd made this probe `Serving`.
    let _inherited = crate::commands::test_support::stale_socket(&socket);
    assert!(socket.exists(), "the stale socket file must remain");
    let outcome = super::probe_accept_only(&socket).await;
    assert_eq!(outcome, ProbeOutcome::Refused);
    assert_eq!(outcome.health_string(), "down");
    assert!(outcome.is_confirmed_down());
}

/// Why (#10042, fail-open check): no socket at all is the not-running case.
/// What: a missing socket probes `Refused` and renders `down`.
/// Test: This is the test.
#[tokio::test]
async fn accept_probe_reports_a_missing_socket_as_refused() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let outcome = super::probe_accept_only(&tmp.path().join("absent.sock")).await;
    assert_eq!(outcome, ProbeOutcome::Refused);
    assert_eq!(outcome.health_string(), "down");
}

/// Why (#6277): a socket carries no HTTP status code, so `classify_response`'s
/// non-2xx arm has no analogue and an error frame needs its own verdict. What
/// must NOT happen is the error being read as evidence the daemon is dead: it
/// accepted the connection, read the frame, and chose to refuse — the strongest
/// available evidence that it is alive.
/// What: an `error` frame classifies as `RpcError` carrying the code, renders
/// `down` for display, and is NOT confirmed-down.
/// Test: This is the test.
#[test]
fn classify_rpc_response_reports_an_error_frame_as_answered_not_down() {
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "error": {"code": -32601, "message": "unknown method"},
    });
    let outcome = classify_rpc_response(&frame);
    assert!(
        matches!(outcome, ProbeOutcome::RpcError { code: -32601, .. }),
        "got {outcome:?}"
    );
    assert_eq!(outcome.health_string(), "down");
    assert!(
        !outcome.is_confirmed_down(),
        "a daemon that answered must never authorise a kickstart (#4246)"
    );
}

/// Why: the envelope check is what stops a squatter on the socket path reading
/// as trusty-review. It is the same rule `classify_response` applies to an HTTP
/// body, and it has to survive the transport swap.
/// What: a `result` with no string `status` is `BadEnvelope`, not `Serving`.
/// Test: This is the test.
#[test]
fn classify_rpc_response_rejects_a_non_trusty_result() {
    let frame = serde_json::json!({"jsonrpc": "2.0", "id": 1, "result": {"hello": "world"}});
    let outcome = classify_rpc_response(&frame);
    assert!(
        matches!(outcome, ProbeOutcome::BadEnvelope { .. }),
        "got {outcome:?}"
    );
    assert!(!outcome.is_confirmed_down());
}

/// Why (#6277): JSON-RPC 2.0 §5 says a response carries EXACTLY one of `result`
/// and `error`. A frame with both is malformed, and an earlier version of
/// `classify_rpc_response` silently took the error branch — reporting a specific
/// coded reason read off a frame whose shape already proves the sender is not
/// speaking the protocol. A squatter that emits both would have been described
/// with far more confidence than it earned.
/// What: a both-present frame is `BadEnvelope`, and — like every other answered
/// outcome — is not confirmed-down.
/// Test: This is the test.
#[test]
fn classify_rpc_response_rejects_a_frame_carrying_both_result_and_error() {
    let frame = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"status": "ok", "version": "9.9.9"},
        "error": {"code": -32603, "message": "handler failed"},
    });
    let outcome = classify_rpc_response(&frame);
    assert!(
        matches!(outcome, ProbeOutcome::BadEnvelope { .. }),
        "a frame carrying both halves is malformed, not a health answer and not \
         a coded refusal; got {outcome:?}"
    );
    assert!(!outcome.is_confirmed_down());
}

/// Why: the whole point of the UDS leg — a real socket answering a real
/// `review.health` frame must reach `Serving` with the version the status table
/// renders, through the SAME `effective_status` the HTTP legs use.
/// What: binds a socket, answers one frame with the captured real payload, and
/// asserts the probe reads it.
/// Test: This is the test.
#[tokio::test]
async fn probe_uds_reads_the_health_envelope_off_a_result_frame() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let socket = tmp.path().join("sockets").join("review.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");

    tokio::spawn(async move {
        let Ok((mut conn, _)) = listener.accept().await else {
            return;
        };
        let mut sink = Vec::new();
        let _ = conn.read_to_end(&mut sink).await;
        let reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{REAL_REVIEW}}}\n");
        let _ = conn.write_all(reply.as_bytes()).await;
        let _ = conn.flush().await;
    });

    let outcome = super::probe_socket(&socket, "review.health").await;
    match outcome {
        ProbeOutcome::Serving { status, version } => {
            assert_eq!(status, "ok");
            assert_eq!(version.as_deref(), Some("0.10.1"));
        }
        other => panic!("a live socket must be Serving, got {other:?}"),
    }
}

/// REGRESSION (#6277): an absent socket is `Refused`, matching what a closed TCP
/// port produces, so `verify_tail`'s existing gate behaves identically across
/// the two transports.
/// What: probes a path nothing has ever bound.
/// Test: This is the test.
#[tokio::test]
async fn probe_uds_reports_refused_for_an_absent_socket() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let outcome = super::probe_socket(&tmp.path().join("absent.sock"), "review.health").await;
    assert_eq!(outcome, ProbeOutcome::Refused, "got {outcome:?}");
    assert!(
        outcome.is_confirmed_down(),
        "nothing accepted the connection, which IS the evidence a repair needs"
    );
}

/// REGRESSION (#6630): trusty-memory's `memory.health` binds `HealthQuery`, a
/// plain derived `Deserialize` that refuses a `null` params value even though
/// every field of the struct is `#[serde(default)]` — that attribute governs a
/// MISSING key inside an object, not a `null` standing in for the object
/// itself. A request with no `params` field decodes server-side as `Value::
/// Null`, so a live trusty-memory answered every `tctl` probe with a coded
/// `invalid_params` error and `stack doctor` printed `health:down` for a
/// healthy daemon — the exact symptom #6630 reported. `analyze.health` and
/// `search.health` bind `NoParams` (an `IgnoredAny` deserializer that accepts
/// anything, `null` included), which is why only trusty-memory was affected.
///
/// What: binds a socket, captures the raw request bytes `probe_socket` sends,
/// and asserts the parsed frame carries a `params` field that is a JSON object
/// (never absent, never `null`) — the shape a strict handler like
/// `HealthQuery` can decode. The stub still answers so the call completes.
/// Test: This is the test.
#[tokio::test]
async fn probe_uds_sends_explicit_empty_params_so_a_strict_handler_answers() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let tmp = tempfile::TempDir::new().expect("tempdir");
    let socket = tmp.path().join("sockets").join("memory.sock");
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");

    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let Ok((mut conn, _)) = listener.accept().await else {
            return;
        };
        let mut buf = vec![0u8; 4096];
        let n = conn.read(&mut buf).await.unwrap_or(0);
        let _ = tx.send(buf[..n].to_vec());
        let reply = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"status\":\"ok\"}}\n";
        let _ = conn.write_all(reply.as_bytes()).await;
        let _ = conn.flush().await;
    });

    let outcome = super::probe_socket(&socket, "memory.health").await;
    assert!(
        matches!(outcome, ProbeOutcome::Serving { .. }),
        "got {outcome:?}"
    );

    let sent = rx.await.expect("the request frame must be captured");
    let frame: serde_json::Value =
        serde_json::from_slice(&sent).expect("the sent frame must be valid JSON");
    assert!(
        frame
            .get("params")
            .is_some_and(serde_json::Value::is_object),
        "params must be an explicit object, never absent or null: {frame}"
    );
}

/// A short-path data dir for a test that has to BIND the derived socket.
///
/// Why not `test_support::stub_data_dir`: a `sun_path` is 104 bytes on macOS,
/// and that helper's name carries the app, the pid and a nanosecond timestamp
/// under `/var/folders/...`, which overruns the budget before
/// `trusty-search/trusty-search.sock` is appended. `bind_hardened` would fail
/// on the path length rather than on anything this test is about.
///
/// # Preconditions
/// The caller MUST be holding [`ENV_TEST_LOCK`] — the override is process-global.
/// # Postconditions
/// Returns the created directory; teardown is `clear_data_dir_override`.
/// Test: used by `search_is_probed_over_its_socket`, `mpm_is_probed_over_its_socket`.
fn short_data_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(format!("/tmp/tctl-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create short data dir");
    unsafe {
        // SAFETY: serialised by ENV_TEST_LOCK; no concurrent env access in this crate's tests.
        std::env::set_var(trusty_common::DATA_DIR_OVERRIDE_ENV, &dir);
    }
    dir
}

/// REGRESSION (#9214): trusty-search is probed over its socket alone; a
/// recorded `http_addr` is never dialled.
///
/// Why: the daemon binds no TCP port, so whatever answers on an old
/// `http_addr` is not trusty-search. Reading it as the daemon would report a
/// stranger as healthy and hide a search daemon that is down. Every published
/// trusty-search since 0.50 serves the socket, so the #6285 HTTP leg has no
/// installed daemon left to protect.
/// What: no socket bound, a live HTTP stub on the recorded `http_addr`;
/// asserts the verdict is NOT `Serving` — it is the socket's refusal.
/// Test: This is the test.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn search_never_dials_a_recorded_http_addr() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let recorded = stub_once(OK_LINE, REAL_SEARCH).await;
    let dir = short_data_dir("9214");
    trusty_common::write_daemon_addr("trusty-search", &recorded).expect("plant http_addr");
    let socket = uds_socket_for("trusty-search").expect("search resolves a socket");
    let _ = std::fs::remove_file(&socket);

    let outcome = probe_daemon_http("trusty-search", "trusty-search").await;
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert!(
        !matches!(outcome, ProbeOutcome::Serving { .. }),
        "an HTTP stub on a stale http_addr must not read as trusty-search: {outcome:?}"
    );
}

/// REGRESSION (#6285, #9214): a trusty-search that serves the socket is read
/// off it.
///
/// Why: the socket is trusty-search's only transport, and a dead `http_addr`
/// an older build left must not drag the verdict down.
/// What: binds the derived socket, answers one `search.health` frame, and
/// points `http_addr` at an address nothing listens on. Asserts `Serving` and
/// not confirmed-down.
/// Test: This is the test.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn search_is_probed_over_its_socket() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = short_data_dir("6285");
    trusty_common::write_daemon_addr("trusty-search", &dead_addr()).expect("plant http_addr");
    let socket = uds_socket_for("trusty-search").expect("search resolves a socket");
    let _ = std::fs::remove_file(&socket);
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");

    tokio::spawn(async move {
        let Ok((mut conn, _)) = listener.accept().await else {
            return;
        };
        let mut sink = Vec::new();
        let _ = conn.read_to_end(&mut sink).await;
        let reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{REAL_SEARCH}}}\n");
        let _ = conn.write_all(reply.as_bytes()).await;
        let _ = conn.flush().await;
    });

    let outcome = probe_daemon_http("trusty-search", "trusty-search").await;
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert!(
        matches!(outcome, ProbeOutcome::Serving { .. }),
        "a search daemon answering search.health must be Serving; got {outcome:?}"
    );
    assert!(
        !outcome.is_confirmed_down(),
        "a dead http_addr must not outrank a socket that answered"
    );
}

/// REGRESSION (#6288 PR 1b): trusty-mpm is probed over its socket alone; the
/// `http_addr` its daemon still records for the retiring 7880 bind is never
/// dialled.
///
/// Why: once PR 2 retires the bind, whatever answers on that recorded address
/// is not trusty-mpm, and reading it as the daemon would report a stranger as
/// healthy.
/// What: no socket bound, a live HTTP stub answering trusty-mpm's own
/// `/health` payload on the recorded `http_addr`; the verdict must NOT be
/// `Serving` — it is the socket's refusal.
/// Test: This is the test.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn mpm_never_dials_a_recorded_http_addr() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let recorded = stub_once(OK_LINE, REAL_MPM).await;
    let dir = short_data_dir("6288");
    trusty_common::write_daemon_addr("trusty-mpm", &recorded).expect("plant http_addr");
    let socket = trusty_common::daemon_socket_path("trusty-mpm").expect("mpm socket path");
    let _ = std::fs::remove_file(&socket);

    let outcome = probe_daemon_http("trusty-mpm", "trusty-mpm").await;
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert!(
        !matches!(outcome, ProbeOutcome::Serving { .. }),
        "an HTTP stub on the recorded http_addr must not read as trusty-mpm: {outcome:?}"
    );
    assert_eq!(
        outcome,
        ProbeOutcome::Refused,
        "an absent socket is a refusal"
    );
}

/// REGRESSION (#6288 PR 1b): a trusty-mpm daemon answering `mpm.health` on its
/// socket is `Serving`, whatever a dead `http_addr` says.
/// What: binds the derived socket, answers one frame with trusty-mpm's real
/// health payload, and plants an `http_addr` nothing listens on.
/// Test: This is the test.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn mpm_is_probed_over_its_socket() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = short_data_dir("6288s");
    trusty_common::write_daemon_addr("trusty-mpm", &dead_addr()).expect("plant http_addr");
    let socket = trusty_common::daemon_socket_path("trusty-mpm").expect("mpm socket path");
    let _ = std::fs::remove_file(&socket);
    let listener = trusty_common::uds::bind_hardened(&socket).expect("bind");

    let seen = tokio::spawn(async move {
        let Ok((mut conn, _)) = listener.accept().await else {
            return serde_json::Value::Null;
        };
        let mut raw = Vec::new();
        let _ = conn.read_to_end(&mut raw).await;
        let reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{REAL_MPM}}}\n");
        let _ = conn.write_all(reply.as_bytes()).await;
        let _ = conn.flush().await;
        serde_json::from_slice(&raw).unwrap_or(serde_json::Value::Null)
    });

    let outcome = probe_daemon_http("trusty-mpm", "trusty-mpm").await;
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert!(
        matches!(outcome, ProbeOutcome::Serving { .. }),
        "an mpm daemon answering mpm.health must be Serving; got {outcome:?}"
    );
    let request = seen.await.expect("the stub task");
    assert_eq!(request["method"], "mpm.health", "{request}");
}

/// Why: a member that still serves TCP is probed at the address it recorded,
/// with its documented default as the second leg — a daemon that walked off its
/// default is reachable through the first, and one that never recorded through
/// the second. #6286 moved this test off trusty-memory and #9214 off
/// trusty-search, which both serve a socket now; trusty-console still serves
/// TCP.
/// What: with a planted `http_addr`, both legs resolve.
/// Test: This is the test.
#[test]
fn resolve_probe_bases_reads_http_addr() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = crate::commands::test_support::stub_data_dir("trusty-console", "127.0.0.1:7999");
    let (recorded, fixed) = resolve_probe_bases("trusty-console", "trusty-console");
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert_eq!(recorded.as_deref(), Some("http://127.0.0.1:7999"));
    assert_eq!(fixed.as_deref(), Some("http://127.0.0.1:7788"));
}

/// Why: a member with neither a recorded address nor a documented default must
/// yield `NoAddress` — a clean "nothing to probe" — rather than a guessed port.
/// `NoAddress` is deliberately NOT confirmed-down: we observed nothing, so there
/// is no evidence to restart on.
/// What: an empty data dir plus a binary absent from the port table resolves to
/// two `None`s, and `probe_bases` on them is `NoAddress`.
/// Test: This is the test.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn probe_no_address_when_nothing_resolves() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = crate::commands::test_support::stub_empty_data_dir("probe-noaddr");
    let (recorded, fixed) = resolve_probe_bases("nobody-home-4246", "nobody-home-4246");
    assert_eq!(recorded, None);
    assert_eq!(fixed, None);

    let client = build_probe_client().expect("probe client builds");
    let outcome = probe_bases(&client, recorded, fixed).await;
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert_eq!(outcome, ProbeOutcome::NoAddress);
    assert!(!outcome.is_confirmed_down());
}

/// Why: the end-to-end async entry point must actually wire resolution to the
/// transport — the two halves being individually correct does not prove
/// `probe_daemon_http` composes them. Uses a binary absent from the port table so
/// the ONLY leg is the `http_addr` the test plants, making the assertion
/// independent of whatever daemons are running on the developer's machine.
/// What: plants an `http_addr` pointing at a live stub and asserts
/// `probe_daemon_http` reports it serving.
/// Test: This is the test.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::await_holding_lock)]
async fn probe_uses_http_addr_when_fixed_port_unknown() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let addr = stub_once(OK_LINE, r#"{"status":"ok","version":"1.2.3"}"#).await;
    let app = "probe-http-e2e-4246";
    let dir = crate::commands::test_support::stub_data_dir(app, &addr);
    let outcome = probe_daemon_http(app, app).await;
    crate::commands::test_support::clear_data_dir_override(&dir);

    assert_eq!(
        outcome,
        ProbeOutcome::Serving {
            status: "ok".to_owned(),
            version: Some("1.2.3".to_owned()),
        }
    );
}

// ── The derived views ───────────────────────────────────────────────────────

/// Why: six existing call sites render `health_string()` into human tables and
/// `--json` contracts, and `VerifyTailReport::build` / `status`'s exit code both
/// branch on the exact words. Pin every variant's mapping so the vocabulary
/// cannot drift silently.
///
/// The `BadEnvelope` → `down` choice is deliberate and load-bearing: mapping it
/// to `unknown` (which `verified` tolerates) would print `VERIFIED` / exit 0 for
/// a stack about which we hold no health information at all.
/// What: asserts the string for each variant.
/// Test: This is the test.
#[test]
fn health_string_maps_every_variant() {
    assert_eq!(ProbeOutcome::NotInstalled.health_string(), "not_installed");
    assert_eq!(ProbeOutcome::Unprobeable.health_string(), "unknown");
    assert_eq!(ProbeOutcome::NoAddress.health_string(), "down");
    assert_eq!(ProbeOutcome::Refused.health_string(), "down");
    assert_eq!(ProbeOutcome::Timeout.health_string(), "down");
    assert_eq!(
        ProbeOutcome::HttpError { status: 502 }.health_string(),
        "down"
    );
    assert_eq!(
        ProbeOutcome::BadEnvelope {
            got: "?".to_owned()
        }
        .health_string(),
        "down",
        "a bad envelope must not be laundered into a tolerated `unknown`"
    );
    assert_eq!(
        ProbeOutcome::ProbeFailed {
            detail: "?".to_owned()
        }
        .health_string(),
        "down"
    );
    assert_eq!(
        ProbeOutcome::Serving {
            status: "ok".to_owned(),
            version: None
        }
        .health_string(),
        "healthy"
    );
    assert_eq!(
        ProbeOutcome::Serving {
            status: "degraded".to_owned(),
            version: None
        }
        .health_string(),
        "stale"
    );
}

/// Why: `tctl up`'s `ensure_member` branches on `MemberHealth`, not on a string.
/// `Unprobeable` must map to `Down` (not to a health verdict) so a member whose
/// health could not be established falls through to its idempotent `start`.
/// (#4925: trusty-mpm is no longer that member — it is probed over HTTP and
/// reaches a real verdict; only a non-daemon is `Unprobeable` now.)
/// What: asserts the `MemberHealth` for each variant.
/// Test: This is the test.
#[test]
fn member_health_maps_every_variant() {
    assert_eq!(
        ProbeOutcome::NotInstalled.member_health(),
        MemberHealth::NotInstalled
    );
    assert_eq!(
        ProbeOutcome::Unprobeable.member_health(),
        MemberHealth::Down,
        "an unestablished health must fall through to the idempotent `start`"
    );
    for down in [
        ProbeOutcome::NoAddress,
        ProbeOutcome::Refused,
        ProbeOutcome::Timeout,
        ProbeOutcome::HttpError { status: 500 },
        ProbeOutcome::BadEnvelope {
            got: "?".to_owned(),
        },
        ProbeOutcome::ProbeFailed {
            detail: "?".to_owned(),
        },
    ] {
        assert_eq!(down.member_health(), MemberHealth::Down, "{down:?}");
    }
    assert_eq!(
        ProbeOutcome::Serving {
            status: "running".to_owned(),
            version: None
        }
        .member_health(),
        MemberHealth::HealthyVersionOk
    );
}

/// Why: pins the deliberate ASYMMETRY between the display vocabulary and the
/// repair gate, which is otherwise a trap: `health_string()` and
/// `is_confirmed_down()` disagree by design, and a future caller who conflates
/// them ("it says `down`, so restart it") reintroduces #4246 in one line.
/// `NoAddress` is the sharpest case — it reports `down` on purpose, because
/// mapping it to `unknown` would make `VerifyTailReport::build` and `status`'s
/// exit code report `VERIFIED` for a member whose address never resolved, yet
/// nothing was ever observed about it so there is nothing to repair.
///
/// Asserting the asymmetry EXISTS (rather than only asserting each view
/// separately, as the two sibling tests do) is what stops it being quietly
/// "tidied" into equivalence: if someone makes the sets coincide, this fails.
/// What: asserts `NoAddress` specifically maps to `down` while not being
/// confirmed-down; then, over every `down`-rendering variant, that the
/// confirmed-down set is a STRICT subset — non-empty on both sides.
/// Test: This is the test.
#[test]
fn down_health_string_is_not_a_kickstart_licence() {
    // The named trap, spelled out: `down` for display, no repair authorisation.
    assert_eq!(ProbeOutcome::NoAddress.health_string(), "down");
    assert!(
        !ProbeOutcome::NoAddress.is_confirmed_down(),
        "NoAddress reports `down` but observed NOTHING — it must never authorise \
         a kickstart. If this ever flips, `tctl install` can hard-restart a member \
         whose address simply failed to resolve."
    );

    let down_renderers = [
        ProbeOutcome::NoAddress,
        ProbeOutcome::Refused,
        ProbeOutcome::Timeout,
        ProbeOutcome::HttpError { status: 502 },
        // #6277: the UDS analogue of `HttpError`, and it renders `down` for the
        // same reason — a daemon that refused with a code is not healthy, and
        // the only non-`down` words available (`unknown`, `stale`) are tolerated
        // by `VerifyTailReport::build` and `status`'s exit code, so either would
        // print VERIFIED for a stack with a refusing daemon in it. The safety
        // comes from `is_confirmed_down`, which this test's partition pins.
        ProbeOutcome::RpcError {
            code: -32601,
            message: "unknown method".to_owned(),
        },
        ProbeOutcome::BadEnvelope {
            got: "<html>squatter</html>".to_owned(),
        },
        ProbeOutcome::ProbeFailed {
            detail: "no runtime".to_owned(),
        },
    ];
    let (repairable, benign): (Vec<_>, Vec<_>) = down_renderers
        .iter()
        .inspect(|o| {
            assert_eq!(o.health_string(), "down", "{o:?} must render `down`");
        })
        .partition(|o| o.is_confirmed_down());

    assert!(
        !benign.is_empty(),
        "the invariant under test is that `down` does NOT imply confirmed-down; if \
         every down-rendering variant is confirmed-down, the display string has \
         become a repair authorisation and #4246's gate is gone"
    );
    assert!(
        !repairable.is_empty(),
        "the mirror property: some `down` MUST still authorise repair, or a \
         genuinely dead daemon is never kickstarted (#2498)"
    );
}

/// Why: THE gate. `launchctl kickstart -k` is destructive — no `ExitTimeOut` in
/// the shared plist renderer means launchd SIGKILLs 20s after SIGTERM, inside
/// trusty-search's ≥30s-per-index flush budget — so only an observation at the
/// TRANSPORT layer may authorise it. Everything else means *something* answered,
/// or that we never looked.
/// What: exhaustive over every variant: exactly `Refused` and `Timeout` are
/// confirmed-down.
/// Test: This is the test.
#[test]
fn only_transport_failures_are_confirmed_down() {
    assert!(ProbeOutcome::Refused.is_confirmed_down());
    assert!(ProbeOutcome::Timeout.is_confirmed_down());
    for benign in [
        ProbeOutcome::NotInstalled,
        ProbeOutcome::Unprobeable,
        ProbeOutcome::NoAddress,
        ProbeOutcome::HttpError { status: 503 },
        // #6277: a JSON-RPC error frame means the daemon accepted the
        // connection, read the frame, and chose to refuse — the strongest
        // available evidence it is ALIVE, so it must never authorise a repair.
        ProbeOutcome::RpcError {
            code: -32603,
            message: "handler failed".to_owned(),
        },
        ProbeOutcome::BadEnvelope {
            got: "clap: unexpected argument '--json'".to_owned(),
        },
        ProbeOutcome::ProbeFailed {
            detail: "no runtime".to_owned(),
        },
        ProbeOutcome::Serving {
            status: "ok".to_owned(),
            version: None,
        },
        ProbeOutcome::Serving {
            status: "degraded".to_owned(),
            version: None,
        },
    ] {
        assert!(
            !benign.is_confirmed_down(),
            "{benign:?} must never authorise a destructive kickstart"
        );
    }
}

/// Why (#6350): `on_demand_member` decides whether a not-answering socket is a
/// failure or a resting state, and it can only decide that for a member that
/// HAS a socket. A name here that `uds_socket_for` does not know would make the
/// predicate dead code that silently never fires.
/// Test: this is the test.
#[test]
fn on_demand_members_are_a_subset_of_the_uds_members() {
    assert!(
        on_demand_member("trusty-analyze"),
        "trusty-analyze is the on-demand member #6350 introduced"
    );
    assert!(
        uds_socket_for("trusty-analyze").is_some(),
        "an on-demand member must have a socket to be probed over"
    );
    for resident in ["trusty-review", "trusty-memory", "trusty-search"] {
        assert!(
            !on_demand_member(resident),
            "{resident} is still resident; a dead socket there IS a failure"
        );
    }
}

/// #11074: only the console gets the console token; every other member's
/// probe is unchanged.
#[test]
fn console_token_is_for_the_console_only_11074() {
    for other in [
        "trusty-memory",
        "trusty-search",
        "trusty-mpm",
        "trusty-events",
    ] {
        assert!(console_token_for(other).is_none(), "{other}");
    }
}

/// #11074: a console with its token on answers `/health` only to a caller
/// that sends it. The stub answers 200 to the right bearer and 401 to
/// anything else, so the plain client must read `HttpError` and the console
/// client `Serving`.
#[tokio::test]
async fn console_probe_sends_the_token_11074() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    const TOKEN: &str = "beefcafe11074beefcafe11074beefcafe11074beef";
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("console-token");
    std::fs::write(&path, TOKEN).expect("write token");
    std::fs::set_permissions(
        &path,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600),
    )
    .expect("chmod");
    let token = trusty_common::console_token::load_from_path(&path).expect("token loads");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let base = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let want = format!("authorization: bearer {}", TOKEN.to_ascii_lowercase());
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..n]).to_ascii_lowercase();
            let (status, body) = if head.contains(&want) {
                ("200 OK", r#"{"status":"ok","version":"0.14.0"}"#)
            } else {
                ("401 Unauthorized", r#"{"error":"unauthorized"}"#)
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let plain = build_probe_client().expect("plain client");
    let refused = probe_bases(&plain, Some(base.clone()), None).await;
    assert!(
        matches!(refused, ProbeOutcome::HttpError { status: 401, .. }),
        "{refused:?}"
    );
    let client = build_console_probe_client(&token).expect("console client");
    let served = probe_bases(&client, Some(base), None).await;
    assert!(matches!(served, ProbeOutcome::Serving { .. }), "{served:?}");
}

/// REGRESSION (#12486): an on-demand trusty-analyze that exits before binding
/// reports the child's own stderr, not a bare exit status.
///
/// Why: the probe starts the child `quiet`, so its stderr goes to a log beside
/// the socket. A clean-HOME rehearsal saw `tctl status` and `verify` report
/// only `exit status: 1`, with the reason left unread in that log.
/// What: puts a stand-in `trusty-analyze` first on `PATH` that prints one
/// error line and exits 1; asserts the probe is a failure (never `Serving`)
/// whose detail carries that line.
/// Test: This is the test.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn analyze_spawn_failure_carries_the_child_stderr_tail() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let bin = tempfile::tempdir().expect("bin dir");
    crate::commands::test_support::write_exec_script(
        &bin.path().join("trusty-analyze"),
        "#!/bin/sh\necho 'Error: cannot resolve the install paths for the facts store' >&2\nexit 1\n",
    );
    let prev_path = std::env::var_os("PATH").unwrap_or_default();
    let mut parts = vec![bin.path().to_path_buf()];
    parts.extend(std::env::split_paths(&prev_path));
    let dir = short_data_dir("12486");
    unsafe {
        // SAFETY: serialised by ENV_TEST_LOCK; restored below before the lock drops.
        std::env::set_var("PATH", std::env::join_paths(parts).expect("join PATH"));
        std::env::remove_var(trusty_common::uds::ANALYZE_EXTERNAL_ENV);
    }
    let socket = uds_socket_for("trusty-analyze").expect("analyze resolves a socket");
    let _ = std::fs::remove_file(&socket);

    let outcome = probe_daemon_http("trusty-analyze", "trusty-analyze").await;
    unsafe {
        // SAFETY: as above.
        std::env::set_var("PATH", &prev_path);
    }
    crate::commands::test_support::clear_data_dir_override(&dir);

    match outcome {
        ProbeOutcome::ProbeFailed { detail } => assert!(
            detail.contains("cannot resolve the install paths for the facts store"),
            "the failure must carry the child's stderr: {detail}"
        ),
        other => panic!("a child that exits 1 must be a probe failure: {other:?}"),
    }
}
