//! The `page_headers` tool of `trusty-browser-mcp` against a scripted
//! `agent.sock` and a real secrets server in process (#14102). The scripted
//! broker is this test process, so the grants name it and it can use them.

use super::secrets::Secrets;
use super::*;

const CANARY: &str = "CANARY-14102-tool-c0ffee";
const SITE: &str = "https://app.example.test";
const ATTACHED: &str =
    r#"{"ok":true,"grant":"g-0123456789ab","profile":"p1","email":"a@example.com"}"#;

/// `mcp` runs in the checkout with the test home; `state` holds `agent.sock`.
fn spawn(state: &Path, secrets: &Secrets) -> Mcp {
    let mut command = Command::new(EXE);
    command
        .args(["--state", state.to_str().expect("utf-8")])
        .env("HOME", &secrets.home)
        // #14102: an installed trusty-secrets never takes a dead test server's place.
        .env(trusty_secrets::server::SECRETS_EXTERNAL_ENV, "1")
        .current_dir(&secrets.repo);
    Mcp::start(command)
}

fn call(mcp: &mut Mcp, tool: &str, args: &str) -> String {
    mcp.send(&format!(
        r#"{{"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {{"name": "{tool}", "arguments": {args}}}}}"#
    ));
    mcp.recv()
}

fn header(name: &str, value_ref: &str) -> String {
    format!(r#"{{"name":"{name}","value_ref":"{value_ref}"}}"#)
}

fn args(headers: &str) -> String {
    format!(r#"{{"lease":"L1","origin":"{SITE}","headers":{headers}}}"#)
}

/// One grant per header goes out in the frame, the broker's answer comes back
/// as it is, refusal codes included, and every unused grant is revoked by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_headers_sends_one_grant_per_header_and_revokes_it() {
    let secrets = Secrets::start(&[("ONE_KEY", CANARY), ("TWO_KEY", CANARY)]).await;
    secrets.gate.list("ONE_KEY", SITE);
    secrets.gate.list("TWO_KEY", SITE);
    let dir = private_dir();
    let broker = FakeBroker::start(&dir.path().join("agent.sock"));
    let refusals = ["HeadersUnsupported", "HeadersFailed", "BrowserDisconnected"];
    let done = format!(r#"{{"ok":true,"tab":7,"origin":"{SITE}","headers":["X-One","X-Two"]}}"#);
    let mut replies = vec![Some(ATTACHED.to_owned()), Some(done.clone())];
    replies.extend(refusals.map(|c| Some(format!(r#"{{"ok":false,"error":"{c}"}}"#))));
    replies.push(Some(
        r#"{"ok":true,"tab":7,"origin":null,"headers":[]}"#.to_owned(),
    ));
    broker.queue(replies);
    let mut mcp = spawn(dir.path(), &secrets);
    call(&mut mcp, "browser_connect", "{}");
    broker.take_frames();
    let two = [
        header("X-One", "secret://ONE_KEY"),
        header("X-Two", "secret://TWO_KEY"),
    ];
    let set = args(&format!("[{}]", two.join(",")));
    for turn in 0..=refusals.len() {
        let reply = call(&mut mcp, "page_headers", &set);
        match turn.checked_sub(1) {
            None => assert!(
                reply.contains(&format!(r#""structuredContent":{done}"#)),
                "{reply}"
            ),
            Some(at) => {
                let code = format!(r#"\"error\":\"{}\""#, refusals[at]);
                assert!(reply.contains(&code), "{reply}");
            }
        }
        let frames = broker.take_frames();
        assert_eq!(frames.len(), 1, "{frames:?}");
        let frame = Json::parse(frames[0].as_bytes()).expect("json");
        let keys = ["op", "lease", "origin", "headers"];
        assert!(matches!(&frame, Json::Object(p) if p.iter().map(|(k, _)| k).eq(keys.iter())));
        assert_eq!(frame.get("op"), Some(&Json::from("page_headers")));
        assert_eq!(frame.get("origin"), Some(&Json::from(SITE)));
        let rows = items(frame.get("headers").expect("headers"));
        for (row, key) in rows.iter().zip(["ONE_KEY", "TWO_KEY"]) {
            let token = common::s(row, "grant");
            assert_eq!(token.len(), 64);
            assert_eq!(common::s(row, "value_ref"), format!("secret://{key}"));
            assert!(!reply.contains(token), "a grant token in the reply");
            // This process is the one the grant names, so only the revoke refuses it.
            let read = secrets.read(key, SITE, token).await;
            assert_eq!(read.expect_err("revoked"), "grant_refused");
        }
        assert_eq!(rows.len(), 2);
    }
    // A clear needs neither an origin nor the vault.
    call(&mut mcp, "page_headers", r#"{"lease":"L1","headers":[]}"#);
    let want = r#"{"op": "page_headers", "lease": "L1", "origin": null, "headers": []}"#;
    assert_eq!(broker.take_frames(), [want]);
    // The control: a grant nobody revoked opens.
    let kept = secrets.grant("ONE_KEY", SITE).await;
    assert!(secrets.read("ONE_KEY", SITE, &kept).await.is_ok());
    mcp.finish();
}

/// A denied, missing or literal value, a malformed call and a missing session
/// send no frame, and no answer repeats what the caller sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn page_headers_refusals_send_no_frame_and_echo_nothing() {
    let secrets = Secrets::start(&[("ONE_KEY", CANARY), ("SHUT_KEY", CANARY)]).await;
    secrets.deny("SHUT_KEY");
    for key in ["ONE_KEY", "SHUT_KEY", "NO_SUCH_KEY"] {
        secrets.gate.list(key, SITE);
    }
    let dir = private_dir();
    let broker = FakeBroker::start(&dir.path().join("agent.sock"));
    let mut mcp = spawn(dir.path(), &secrets);
    let good = header("X-One", "secret://ONE_KEY");
    let unconnected = call(&mut mcp, "page_headers", &args(&format!("[{good}]")));
    assert!(unconnected.contains("NotConnected"), "{unconnected}");
    broker.queue(vec![Some(ATTACHED.to_owned())]);
    call(&mut mcp, "browser_connect", "{}");
    broker.take_frames();
    let one = |value_ref: &str| args(&format!("[{}]", header("X-One", value_ref)));
    let second = |value_ref: &str| args(&format!("[{good},{}]", header("X-Two", value_ref)));
    let literal = format!(r#"[{{"name":"X-One","value":"{CANARY}"}}]"#);
    let extra =
        format!(r#"[{{"name":"X-One","value_ref":"secret://ONE_KEY","value":"{CANARY}"}}]"#);
    let cases = [
        (one(CANARY), "not_a_vault_reference"),
        (one("secret://acme/ONE_KEY"), "pinned_reference_unsupported"),
        (one("secret://NO_SUCH_KEY"), "key_not_found"),
        (one("secret://SHUT_KEY"), "key_denied"),
        // The first header's grant is made and taken back.
        (second("secret://SHUT_KEY"), "key_denied"),
        (args(&literal), "headers_malformed"),
        (args(&extra), "headers_malformed"),
        // A wrong type or a missing argument would show its input in the usual report.
        (args(&format!(r#""{CANARY}""#)), "headers_malformed"),
        (
            args(&format!(r#"{{"X-One":"{CANARY}"}}"#)),
            "headers_malformed",
        ),
        (format!(r#"{{"headers":{literal}}}"#), "not_a_string"),
        (
            format!(r#"{{"lease":"L1","origin":["{CANARY}"],"headers":[{good}]}}"#),
            "origin_not_exact",
        ),
        (
            format!(r#"{{"lease":"L1","origin":"{SITE}","headers":[{good}],"{CANARY}":1}}"#),
            "unknown_argument",
        ),
    ];
    for (args, reason) in cases {
        let reply = call(&mut mcp, "page_headers", &args);
        assert!(
            reply.contains(&format!(r#"\"reason\":\"{reason}\""#)),
            "{args}: {reply}"
        );
        assert!(reply.contains(r#""isError":true"#), "{reply}");
        assert!(
            !reply.contains("CANARY") && !reply.contains("secret://"),
            "{reply}"
        );
        assert!(
            broker.take_frames().is_empty(),
            "a refused call sent a frame"
        );
    }
    mcp.finish();
}

/// An unlisted site and a service that cannot check one refuse the whole call
/// at the grant: no frame, no value read, and the agent learns what to ask for.
/// A plain `http` site is refused before any grant is asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unlisted_site_or_an_old_service_refuses_the_call() {
    let secrets = Secrets::start(&[("ONE_KEY", CANARY), ("TWO_KEY", CANARY)]).await;
    secrets.gate.list("ONE_KEY", SITE);
    let dir = private_dir();
    let broker = FakeBroker::start(&dir.path().join("agent.sock"));
    broker.queue(vec![Some(ATTACHED.to_owned())]);
    let mut mcp = spawn(dir.path(), &secrets);
    call(&mut mcp, "browser_connect", "{}");
    broker.take_frames();
    let two = [
        header("X-One", "secret://ONE_KEY"),
        header("X-Two", "secret://TWO_KEY"),
    ];
    let both = args(&format!("[{}]", two.join(",")));
    let mut refused = |args: &str, says: &[&str], grants: &[&str]| {
        secrets.gate.seen.lock().expect("seen").clear();
        let reply = call(&mut mcp, "page_headers", args);
        for part in says {
            assert!(reply.contains(part), "{part}: {reply}");
        }
        assert!(
            !reply.contains("CANARY") && !reply.contains("secret://"),
            "{reply}"
        );
        assert!(
            broker.take_frames().is_empty(),
            "a refused call sent a frame"
        );
        let seen = secrets.gate.seen.lock().expect("seen");
        let methods: Vec<_> = seen.iter().map(|(m, _)| m.as_str()).collect();
        assert_eq!(methods, grants);
        let asked = seen.iter().filter(|(m, _)| m == "secrets.grant");
        assert!(asked.map(|(_, to)| to).all(|to| to == SITE), "{seen:?}");
    };
    let unlisted = [
        r#"\"error\":\"SecretRefused\""#,
        r#"\"reason\":\"site_not_listed\""#,
        r#"\"key\":\"TWO_KEY\""#,
        &format!(r#"\"origin\":\"{SITE}\""#),
        "ask the user to list this origin for this key in secrets.header_sites",
    ];
    // The first header's grant is made and taken back.
    let calls = ["secrets.grant", "secrets.grant", "secrets.revoke"];
    refused(&both, &unlisted, &calls);
    for site in ["http://app.example.test", "http://192.168.0.2:8080"] {
        let plain = both.replace(SITE, site);
        refused(&plain, &[r#"\"reason\":\"origin_needs_https\""#], &[]);
    }
    let spelled = both.replace(SITE, "https://App.example.test:443/");
    refused(&spelled, &[r#"\"reason\":\"origin_not_exact\""#], &[]);
    secrets.gate.grow_old();
    let old = [
        r#"\"reason\":\"secrets_service_too_old\""#,
        "ask the user to update trusty-secrets",
    ];
    refused(&both, &old, &["secrets.grant"]);
    mcp.finish();
}

/// The schema lists the tool's own arguments, and the help says what the owner
/// accepted as limits.
#[test]
fn page_headers_help_and_schema_match_the_tool() {
    let list = Json::parse(trusty_browser::mcp_tools::CONNECT_TOOLS.as_bytes()).expect("json");
    let tools = items(list.get("tools").expect("tools"));
    let at = |name: &str| {
        let found = tools
            .iter()
            .position(|t| t.get("name") == Some(&Json::from(name)));
        found.expect("listed")
    };
    let entry = &tools[at("page_headers")];
    let schema = entry.get("inputSchema").expect("schema");
    let Some(Json::Object(props)) = schema.get("properties") else {
        panic!("properties");
    };
    let row = CONNECT
        .iter()
        .position(|t| t.name == "page_headers")
        .expect("row");
    let fields = CONNECT[row].fields.iter().map(|f| f.name);
    assert!(props.iter().map(|(k, _)| k.as_str()).eq(fields));
    assert_eq!(at("page_headers"), row, "listed in the table's order");
    let required = schema
        .get("required")
        .map(|r| r.dumps(false).expect("dumps"));
    assert_eq!(required.as_deref(), Some(r#"["lease","headers"]"#));
    let help = common::s(entry, "description");
    let help = help.split_whitespace().collect::<Vec<_>>().join(" ");
    for says in [
        "``secret://KEY``",
        "only for an origin the user has listed for that key in secrets.header_sites",
        "refused reference keeps the older set in force, while a refusal from the browser",
        "before page_navigate, and before page_capture_network",
        "shared workers and WebSocket connections",
        "other ports and subdomains",
        "nested in another site's frame",
        "every subdomain the user trusts",
        "page text and screenshots",
        "the user cancels the debugging bar: no notice comes, and the call can be repeated",
        "up to about a minute, to this origin only",
        "When another session takes the tab they are cleared first, and your next reply, a refusal too, names the tab and origin once in ``headers_cleared``, with ``confirmed: false`` if the clear was not confirmed",
    ] {
        assert!(help.contains(says), "the help does not say: {says}");
    }
}
