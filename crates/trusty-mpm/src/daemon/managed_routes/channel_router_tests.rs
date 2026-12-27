//! Tests for the daemon side of the channel router (#13417).
//!
//! Why: the daemon env is the production config read, question-table read,
//! ask and Slack post; it must route only from `channel_router`, leave the
//! strict `channels:` ceiling valid, and post with the `bot_ref` token.
//! What: hermetic daemons over a temp home, the fake ask daemon from
//! `channels::router::tests`, and a loopback HTTP server standing in for
//! Slack's Web API. No Slack, no network, no credential store.
//! Test: this is the test module.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex};

use trusty_common::credentials::Secret;

use super::DaemonRouterEnv;
use crate::channels::router::config::load_router;
use crate::channels::router::tests::{ALLOWED, ANSWER, INSTANCE, THREAD, dm, fake_ask_daemon};
use crate::channels::router::{
    ROUTED_ANSWERED, ROUTED_REPLY_FAILED, ROUTER_SENDER_REFUSED, dispatch,
};
use crate::channels::slack_bot::{SendFailure, SlackBot, classify, host_file, host_slack};
use crate::daemon::DaemonState;

/// One request the fake Web API saw: its `Authorization` header and body.
type Seen = (String, serde_json::Value);

/// A loopback stand-in for Slack's Web API answering `n` posts with a DM
/// thread; the requests it saw.
fn fake_slack_api(n: usize) -> (String, std::thread::JoinHandle<Vec<Seen>>) {
    let reply = r#"{"ok":true,"channel":"D0DM","ts":"1700000002.000300"}"#;
    fake_slack_api_answering(n, "200 OK", "", reply)
}

/// [`fake_slack_api`] answering every post with `status` (e.g. `429 Too
/// Many Requests`), the extra header lines `headers` and the body `reply`.
fn fake_slack_api_answering(
    n: usize,
    status: &'static str,
    headers: &'static str,
    reply: &'static str,
) -> (String, std::thread::JoinHandle<Vec<Seen>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = std::thread::spawn(move || {
        let mut seen = Vec::new();
        for _ in 0..n {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().expect("clone"));
            let (mut len, mut auth) = (0usize, String::new());
            loop {
                let mut raw = String::new();
                reader.read_line(&mut raw).expect("header");
                let header = raw.trim_end();
                if header.is_empty() {
                    break;
                }
                let lower = header.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length:") {
                    len = v.trim().parse().expect("length");
                }
                if lower.starts_with("authorization:") {
                    auth = header.to_owned();
                }
            }
            let mut body = vec![0; len];
            reader.read_exact(&mut body).expect("body");
            write!(
                stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\n{headers}\
                 content-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .expect("reply");
            seen.push((auth, serde_json::from_slice(&body).expect("json body")));
        }
        seen
    });
    (format!("http://{addr}"), server)
}

/// The host file under `home`: Slack with both refs, then `router`.
fn write_config(home: &Path, router: &str) {
    let path = host_file(home);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    let text = format!(
        "channels:\n  version: 1\n  slack:\n    enabled: true\n    connection: {{ bot_ref: \
         slack, app_ref: slack-app }}\n    projects: [/abs]\n{router}"
    );
    std::fs::write(&path, text).expect("write config");
}

/// A `channel_router` section binding DMs to the fake instance.
fn router_section() -> String {
    format!(
        "channel_router:\n  enabled: true\n  bindings:\n    - {{ provider: slack, match: dm, \
         instance: {INSTANCE}, allow_users: [{ALLOWED}] }}\n"
    )
}

/// The `bot_ref`s the token door was asked for.
static ASKED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A token door that records its `bot_ref` and never reads a store.
fn fake_token(bot_ref: &str) -> Result<Secret<String>, String> {
    ASKED.lock().expect("asked").push(bot_ref.to_owned());
    Ok(Secret::new("xoxb-test".to_owned()))
}

async fn daemon(root: &Path) -> (Arc<DaemonState>, std::path::PathBuf) {
    let state = Arc::new(DaemonState::with_root_isolated_managed(root.to_path_buf()).await);
    let home = state.user_home().expect("pinned home");
    std::fs::create_dir_all(&home).expect("home");
    (state, home)
}

/// 🔴 #13417: `post_reply` names the thread when there is one, posts at
/// top level when there is none, and sends the token as a bearer.
#[test]
fn slack_bot_post_reply_names_the_thread() {
    let (base, server) = fake_slack_api(2);
    let bot = SlackBot::with_base(base);
    let token = Secret::new("xoxb-test".to_owned());
    bot.post_reply(&token, "D0DM", THREAD, ANSWER)
        .expect("threaded");
    bot.post_reply(&token, "D0DM", "", ANSWER)
        .expect("top level");
    let seen = server.join().expect("server");
    assert_eq!(
        seen[0].1,
        serde_json::json!({ "channel": "D0DM", "text": ANSWER, "thread_ts": THREAD })
    );
    assert_eq!(
        seen[1].1,
        serde_json::json!({ "channel": "D0DM", "text": ANSWER })
    );
    assert!(seen[0].0.ends_with("Bearer xoxb-test"), "{}", seen[0].0);
}

/// 🔴 #13417 C2: `channel_router` beside `channels:` is read by the router,
/// and the strict host ceiling still parses the same file; no file or no
/// home is no routing.
#[tokio::test]
async fn daemon_router_env_reads_channel_router_beside_channels() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let (_state, home) = daemon(tmp.path()).await;
    assert_eq!(load_router(None), Ok(None));
    assert_eq!(load_router(Some(&home)), Ok(None), "no file");
    write_config(&home, &router_section());
    let config = load_router(Some(&home)).expect("read").expect("present");
    assert_eq!(config.dm_binding().expect("dm").instance, INSTANCE);
    let slack = host_slack(Some(&home)).expect("the host ceiling still parses");
    assert_eq!(slack.bot_ref(), Some("slack"));
    write_config(&home, "");
    assert_eq!(load_router(Some(&home)), Ok(None), "absent key");
}

/// 🔴 #13417 S1 + S2: through the production env, an allowlisted DM is
/// asked on the bound instance's socket and answered in its thread, with
/// the token the host's `bot_ref` names; an unlisted sender sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_router_env_routes_a_dm_and_posts_with_the_bot_ref_token() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let (state, home) = daemon(tmp.path()).await;
    write_config(&home, &router_section());
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let (base, server) = fake_slack_api(1);
    let env = DaemonRouterEnv::with_parts(
        Arc::clone(&state),
        dir,
        SlackBot::with_base(base),
        fake_token,
    );
    let outcome = dispatch(&env, dm(ALLOWED, THREAD, "hello")).await;
    assert_eq!(outcome, ROUTED_ANSWERED);
    let seen = server.join().expect("server");
    assert_eq!(
        seen[0].1,
        serde_json::json!({ "channel": "D0DM", "text": ANSWER, "thread_ts": THREAD })
    );
    assert_eq!(*ASKED.lock().expect("asked"), ["slack"], "the token door");
    let refused = dispatch(&env, dm("USTRANGER", THREAD, "hello")).await;
    assert_eq!(refused, ROUTER_SENDER_REFUSED);
    assert_eq!(ask.connections(), 1, "the unlisted sender was asked");
}

/// 🔴 #13417 C2: with no `channel_router`, the production env takes the
/// owner path (`inbound_op`) and asks nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_router_env_without_channel_router_takes_the_owner_path() {
    let tmp = crate::test_support::hermetic_temp_dir();
    let (state, home) = daemon(tmp.path()).await;
    write_config(&home, "");
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let env = DaemonRouterEnv::with_parts(
        state,
        dir,
        SlackBot::with_base("http://127.0.0.1:9"),
        fake_token,
    );
    let outcome = dispatch(&env, dm(ALLOWED, "", "hello")).await;
    assert!(
        !outcome.starts_with("routed") && outcome != ROUTER_SENDER_REFUSED,
        "{outcome}"
    );
    assert_eq!(ask.connections(), 0, "asked");
}

/// 🔴 #13417 S2 (C3): the routed reply's token comes from the host's
/// `bot_ref` alone: the door is asked for the registry variable `slack`
/// maps to and nothing else, a user or app ref never reaches the door, the
/// production env uses this door, and no router source names the retired
/// unit's `com.trusty.agents.slack.*` Keychain items or any other secret
/// reader.
#[tokio::test]
async fn routed_reply_bot_token_comes_from_bot_ref_without_keychain() {
    use crate::channels::slack_bot::{bot_ref, resolve_bot_token_with};
    let tmp = crate::test_support::hermetic_temp_dir();
    let (_state, home) = daemon(tmp.path()).await;
    write_config(&home, &router_section());
    let named = bot_ref(Some(&home)).expect("bot_ref");
    assert_eq!(named, "slack");
    let asked = Mutex::new(Vec::new());
    let token = resolve_bot_token_with(&named, |var| {
        asked.lock().expect("asked").push(var.to_owned());
        Ok("xoxb-test".to_owned())
    })
    .expect("token");
    assert_eq!(token.expose(), "xoxb-test");
    assert_eq!(*asked.lock().expect("asked"), ["SLACK_BOT_TOKEN"]);
    for refused in ["slack-user", "slack-app", ""] {
        let called = std::sync::atomic::AtomicBool::new(false);
        let out = resolve_bot_token_with(refused, |_| {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok("leaked".to_owned())
        });
        assert!(out.is_err(), "{refused}");
        assert!(
            !called.load(std::sync::atomic::Ordering::SeqCst),
            "{refused}: door asked"
        );
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let env_file = src.join("daemon/managed_routes/channel_router.rs");
    let env_text = std::fs::read_to_string(&env_file).expect("read env source");
    assert!(env_text.contains("token: slack_bot::resolve_bot_token,"));
    assert!(env_text.contains("slack_bot::bot_ref(home.as_deref())"));
    let mut files = vec![src.join("channels/router.rs"), env_file];
    for entry in std::fs::read_dir(src.join("channels/router")).expect("dir") {
        files.push(entry.expect("entry").path());
    }
    let forbidden = [
        "com.trusty.agents",
        "find-generic-password",
        "security_framework",
        "keyring",
        "env::var",
        "var_os(",
        "SLACK_BOT_TOKEN",
        "SLACK_APP_TOKEN",
        "resolve_secret(",
        "dotenv",
    ];
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read source");
        for needle in forbidden {
            assert!(!text.contains(needle), "{} names {needle}", file.display());
        }
    }
}

/// 🔴 #13334: main's `post_reply` shares `send`, so a Slack 429 on a routed
/// reply now reads `RateLimited` (was `Rejected("http_429")` from
/// `classify`). The routed outcome code stays `routed_reply_failed`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn post_reply_429_is_rate_limited_routed_outcome_unchanged_13334() {
    /// A token door that records nothing, so `ASKED` stays exact.
    fn quiet_token(_: &str) -> Result<Secret<String>, String> {
        Ok(Secret::new("xoxb-test".to_owned()))
    }
    let (base, server) =
        fake_slack_api_answering(2, "429 Too Many Requests", "Retry-After: 7\r\n", "{}");
    let token = Secret::new("xoxb-test".to_owned());
    let bot = SlackBot::with_base(base.clone());
    let got = tokio::task::spawn_blocking(move || bot.post_reply(&token, "D0DM", THREAD, ANSWER))
        .await
        .expect("post task");
    assert_eq!(got, Err(SendFailure::RateLimited { retry_after_s: 7 }));
    assert_eq!(
        classify(429, "{}"),
        Err(SendFailure::Rejected("http_429".into())),
        "the pre-arm classification"
    );
    let tmp = crate::test_support::hermetic_temp_dir();
    let (state, home) = daemon(tmp.path()).await;
    write_config(&home, &router_section());
    let dir = tmp.path().join("agents");
    let ask = fake_ask_daemon(&dir);
    let env = DaemonRouterEnv::with_parts(state, dir, SlackBot::with_base(base), quiet_token);
    let outcome = dispatch(&env, dm(ALLOWED, THREAD, "hello")).await;
    assert_eq!(outcome, ROUTED_REPLY_FAILED, "the routed outcome code");
    assert_eq!(ask.connections(), 1, "asked once");
    let seen = server.join().expect("server");
    assert_eq!(seen.len(), 2, "one post each, no retry");
}
