//! Unit tests for `mcp_config` — split out to keep the production module
//! under the 500-SLOC cap (mirrors the `native_mcp_tests.rs` /
//! `custom_mcp_tests.rs` split pattern already used in this crate).
//! What: CRUD round-trips for the user-scope `mcpServers` map, the
//! `BUILTIN_MANAGED_MCP_SERVERS`/`UNCONDITIONAL_BUILTIN_MCP_SERVERS`/
//! `CONDITIONAL_BUILTIN_MCP_SERVERS` drift guard, and the trust-derivation
//! coverage for [`super::managed_mcp_server_names`] — including the issue #3934
//! regression (a conditional builtin must drop out of the trust list when its
//! injector toggle is off) and the issue #3950 regression (either builtin —
//! conditional OR unconditional — must drop out when its pin write fails,
//! not merely when a toggle is off).
//! Test: this file IS the test module.

use super::*;
use tempfile::TempDir;

fn stdio(command: &str, args: &[&str]) -> Value {
    let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    build_stdio_entry(command, &args, &Map::new())
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

#[test]
fn strip_arg_separator_removes_only_leading() {
    // The npx shape: a leading `--` is dropped exactly once.
    let args = strings(&["--", "-y", "@modelcontextprotocol/server-github"]);
    assert_eq!(
        strip_arg_separator(&args),
        &["-y", "@modelcontextprotocol/server-github"]
    );
    // Only the FIRST token is stripped — a second leading `--` survives.
    let doubled = strings(&["--", "--", "-y"]);
    assert_eq!(strip_arg_separator(&doubled), &["--", "-y"]);
}

#[test]
fn strip_arg_separator_preserves_deeper_and_absent() {
    // A `--` that is not the first token is a real argument — keep it.
    let deeper = strings(&["run", "--", "tool"]);
    assert_eq!(strip_arg_separator(&deeper), &["run", "--", "tool"]);
    // No separator at all → unchanged.
    let clean = strings(&["-y", "pkg"]);
    assert_eq!(strip_arg_separator(&clean), &["-y", "pkg"]);
    // Empty slice → empty (no panic).
    let empty: Vec<String> = Vec::new();
    assert!(strip_arg_separator(&empty).is_empty());
}

#[test]
fn build_stdio_entry_has_expected_shape() {
    let e = stdio("echo", &["hi"]);
    assert_eq!(e["type"], "stdio");
    assert_eq!(e["command"], "echo");
    assert_eq!(e["args"], serde_json::json!(["hi"]));
    assert!(e.get("env").is_none(), "env omitted when empty");
}

#[test]
fn build_stdio_entry_with_env() {
    let mut env = Map::new();
    env.insert("API_KEY".into(), Value::String("xxx".into()));
    let e = build_stdio_entry("srv", &[], &env);
    assert_eq!(e["env"]["API_KEY"], "xxx");
    assert_eq!(e["args"], serde_json::json!([]), "args always present");
}

#[test]
fn build_remote_entry_http() {
    let e = build_remote_entry(McpTransport::Http, "https://x/mcp", &Map::new());
    assert_eq!(e["type"], "http");
    assert_eq!(e["url"], "https://x/mcp");
    assert!(e.get("headers").is_none());
    // sse shares the shape with a different discriminant.
    let s = build_remote_entry(McpTransport::Sse, "https://x/sse", &Map::new());
    assert_eq!(s["type"], "sse");
}

#[test]
fn build_remote_entry_with_headers() {
    let mut h = Map::new();
    h.insert("Authorization".into(), Value::String("Bearer t".into()));
    let e = build_remote_entry(McpTransport::Http, "https://x", &h);
    assert_eq!(e["headers"]["Authorization"], "Bearer t");
}

#[test]
fn add_then_get_roundtrips() {
    let tmp = TempDir::new().unwrap();
    // config dir does not exist yet — add must create it + a fresh {}.
    let cfg = tmp.path().join("claude-config");
    assert!(add_server(&cfg, "echo", stdio("echo", &["hi"])).unwrap());
    let got = get_server(&cfg, "echo").unwrap().expect("server present");
    assert_eq!(got["command"], "echo");
    // The file must be valid JSON with a top-level mcpServers map.
    let text = std::fs::read_to_string(cfg.join(CLAUDE_JSON)).unwrap();
    let v: Value = serde_json::from_str(&text).unwrap();
    assert!(v["mcpServers"]["echo"].is_object());
}

#[test]
fn add_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    assert!(add_server(&cfg, "echo", stdio("echo", &["hi"])).unwrap());
    // Second identical add → no change, no rewrite.
    assert!(!add_server(&cfg, "echo", stdio("echo", &["hi"])).unwrap());
}

#[test]
fn add_preserves_other_keys() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(
        cfg.join(CLAUDE_JSON),
        r#"{"oauthAccount":{"keep":"me"},"mcpServers":{"pre":{"type":"stdio","command":"pre","args":[]}}}"#,
    )
    .unwrap();
    add_server(&cfg, "echo", stdio("echo", &["hi"])).unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.join(CLAUDE_JSON)).unwrap()).unwrap();
    assert_eq!(v["oauthAccount"]["keep"], "me", "unrelated key preserved");
    assert!(v["mcpServers"]["pre"].is_object(), "existing server kept");
    assert!(v["mcpServers"]["echo"].is_object(), "new server added");
}

#[test]
fn remove_existing_returns_true() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    add_server(&cfg, "echo", stdio("echo", &["hi"])).unwrap();
    assert!(remove_server(&cfg, "echo").unwrap());
    assert!(get_server(&cfg, "echo").unwrap().is_none());
}

#[test]
fn remove_absent_returns_false() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    assert!(!remove_server(&cfg, "nope").unwrap());
}

#[test]
fn get_absent_returns_none() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    assert!(get_server(&cfg, "nope").unwrap().is_none());
}

#[test]
fn list_returns_all_added() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    add_server(&cfg, "a", stdio("a", &[])).unwrap();
    add_server(
        &cfg,
        "b",
        build_remote_entry(McpTransport::Http, "https://b", &Map::new()),
    )
    .unwrap();
    let all = list_servers(&cfg).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all["a"]["type"], "stdio");
    assert_eq!(all["b"]["type"], "http");
}

#[test]
fn add_quarantines_malformed_json() {
    let tmp = TempDir::new().unwrap();
    let cfg = tmp.path().join("cc");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::write(cfg.join(CLAUDE_JSON), b"{ not valid json !!!").unwrap();
    // add must succeed despite the corrupt file.
    add_server(&cfg, "echo", stdio("echo", &["hi"])).unwrap();
    // Issue #4206: the quarantine name is TIMESTAMPED
    // (`.claude.json.corrupt-<stamp>`), not the fixed `.claude.json.corrupt`
    // this used to assert — a fixed name let a second quarantine silently
    // overwrite the first one's record. Match the family by prefix.
    let quarantined: Vec<String> = std::fs::read_dir(&cfg)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| n.starts_with(".claude.json.corrupt"))
        .collect();
    assert_eq!(
        quarantined.len(),
        1,
        "corrupt file quarantined under a timestamped name, not deleted: {quarantined:?}"
    );
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.join(CLAUDE_JSON)).unwrap()).unwrap();
    assert!(v["mcpServers"]["echo"].is_object());
}

#[test]
fn builtin_server_entry_matches_known_servers() {
    // Every name in the builtin list resolves to a stdio launch entry.
    for name in BUILTIN_MANAGED_MCP_SERVERS {
        let e = builtin_server_entry(name).expect("builtin resolves");
        assert_eq!(e["type"], "stdio");
        assert_eq!(e["command"], *name, "command matches the binary name");
        assert!(e["args"].is_array(), "args always present");
    }
    // The exact launch args must stay pinned (parity with ensure_mcp_config).
    assert_eq!(
        builtin_server_entry("trusty-memory").unwrap()["args"],
        serde_json::json!(["serve", "--stdio"])
    );
    assert_eq!(
        builtin_server_entry("trusty-mpm").unwrap()["args"],
        serde_json::json!(["serve", "--stdio"])
    );
    assert_eq!(
        builtin_server_entry("trusty-search").unwrap()["args"],
        serde_json::json!(["serve"])
    );
    // Unknown names yield None.
    assert!(builtin_server_entry("not-a-builtin").is_none());
}

#[test]
fn builtin_mcp_server_split_unions_to_full_set() {
    // Drift guard: UNCONDITIONAL ∪ CONDITIONAL must always equal the full
    // reserved-name set, sorted, with no overlap or omission.
    let mut split: Vec<&str> = UNCONDITIONAL_BUILTIN_MCP_SERVERS
        .iter()
        .chain(CONDITIONAL_BUILTIN_MCP_SERVERS.iter())
        .copied()
        .collect();
    split.sort_unstable();
    assert_eq!(split, BUILTIN_MANAGED_MCP_SERVERS);
}

#[test]
fn managed_mcp_server_names_defaults_to_builtin() {
    let names = managed_mcp_server_names(&serde_json::json!({}));
    assert_eq!(names, vec!["trusty-memory", "trusty-mpm", "trusty-search"]);
}

#[test]
fn managed_mcp_server_names_unions_builtin_with_configured() {
    let config = serde_json::json!({
        "mcpServers": {
            "aaa-custom": { "type": "stdio", "command": "x", "args": [] },
            "trusty-memory": { "type": "stdio", "command": "trusty-memory", "args": [] }
        }
    });
    let names = managed_mcp_server_names(&config);
    // Built-in three (#11795) + the custom server, sorted + deduped (trusty-memory
    // appears once despite being in both the builtin list and the config).
    assert_eq!(
        names,
        vec!["aaa-custom", "trusty-memory", "trusty-mpm", "trusty-search"]
    );
}

#[test]
fn mcp_server_names_reads_workspace_mcp_json() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join(".mcp.json"),
        serde_json::json!({
            "mcpServers": {
                "trusty-mpm": {"type": "stdio", "command": "trusty-mpm", "args": []},
                "tickets-mcp": {"type": "stdio", "command": "tickets-mcp", "args": []},
            }
        })
        .to_string(),
    )
    .unwrap();
    let names = mcp_server_names(tmp.path());
    assert_eq!(names, vec!["tickets-mcp", "trusty-mpm"], "sorted keys");
}

#[test]
fn mcp_server_names_empty_when_absent() {
    let tmp = TempDir::new().unwrap();
    // No .mcp.json written — must not fail, must yield an empty vector.
    assert!(mcp_server_names(tmp.path()).is_empty());
}

// ─── #4181 / ADR-0042: seed_builtin_servers ───────────────────────────────
//
// Seeding declares the framework builtins ONCE in the user-scope `mcpServers`
// map, insert-if-absent, on a path that runs before every launch. The contract
// these tests pin: it inserts what is missing, it never touches what is already
// there, and it never destroys the file it reads — which also holds OAuth state.

/// The default builtin names (#11795: three), sorted, as `seed_builtin_servers` reports them.
fn all_builtins() -> Vec<String> {
    let mut names: Vec<String> = BUILTIN_MANAGED_MCP_SERVERS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    names.sort();
    names
}

fn read_servers(config_dir: &std::path::Path) -> Map<String, Value> {
    let text = std::fs::read_to_string(config_dir.join(".claude.json")).unwrap();
    let val: Value = serde_json::from_str(&text).unwrap();
    val["mcpServers"].as_object().cloned().unwrap_or_default()
}

#[test]
fn seed_builtin_servers_inserts_every_builtin_when_absent() {
    let tmp = TempDir::new().unwrap();
    let seeded = seed_builtin_servers(tmp.path()).unwrap();

    assert_eq!(seeded, all_builtins(), "every builtin must be reported");
    let servers = read_servers(tmp.path());
    for name in BUILTIN_MANAGED_MCP_SERVERS {
        assert_eq!(
            servers.get(*name),
            builtin_server_entry(name).as_ref(),
            "{name} must be written as its canonical builtin entry"
        );
    }
}

#[test]
fn seed_builtin_servers_never_overwrites_an_existing_entry() {
    let tmp = TempDir::new().unwrap();
    // The operator's own declaration, under a builtin name, with a different
    // binary and a pinned index — exactly what `tm mcp add` writes.
    let operator = stdio("/opt/operator/trusty-search", &["serve", "--index", "cto"]);
    add_server(tmp.path(), "trusty-search", operator.clone()).unwrap();

    let seeded = seed_builtin_servers(tmp.path()).unwrap();

    assert_eq!(
        seeded,
        strings(&["trusty-memory", "trusty-mpm"]),
        "the occupied name must not be reported as seeded"
    );
    assert_eq!(
        read_servers(tmp.path()).get("trusty-search"),
        Some(&operator),
        "the operator's entry must survive verbatim — tm mcp add wins"
    );
}

#[test]
fn seed_builtin_servers_is_idempotent() {
    let tmp = TempDir::new().unwrap();
    let claude_json = tmp.path().join(".claude.json");

    assert_eq!(seed_builtin_servers(tmp.path()).unwrap(), all_builtins());
    let first = std::fs::read(&claude_json).unwrap();

    let second_run = seed_builtin_servers(tmp.path()).unwrap();
    assert!(
        second_run.is_empty(),
        "a second run must insert nothing, got {second_run:?}"
    );
    assert_eq!(
        first,
        std::fs::read(&claude_json).unwrap(),
        "a no-op run must not rewrite the file"
    );
}

#[test]
fn seed_builtin_servers_preserves_unrelated_keys() {
    let tmp = TempDir::new().unwrap();
    // `.claude.json` also holds OAuth state and every project's trust — seeding
    // shares the file and must leave the rest of it alone.
    std::fs::write(
        tmp.path().join(".claude.json"),
        serde_json::to_string_pretty(&serde_json::json!({
            "oauthAccount": { "emailAddress": "op@example.com" },
            "projects": { "/w": { "hasTrustDialogAccepted": true } }
        }))
        .unwrap(),
    )
    .unwrap();

    seed_builtin_servers(tmp.path()).unwrap();

    let text = std::fs::read_to_string(tmp.path().join(".claude.json")).unwrap();
    let val: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        val["oauthAccount"]["emailAddress"].as_str(),
        Some("op@example.com"),
        "OAuth state must survive seeding"
    );
    assert_eq!(val["projects"]["/w"]["hasTrustDialogAccepted"], true);
    assert!(val["mcpServers"]["trusty-mpm"].is_object());
}

#[test]
fn seed_builtin_servers_declines_a_malformed_config_without_quarantining() {
    let tmp = TempDir::new().unwrap();
    let claude_json = tmp.path().join(".claude.json");
    let malformed = br#"{"oauthAccount": {"emailAddress": "op@example.com"},"#;
    std::fs::write(&claude_json, malformed).unwrap();

    let seeded = seed_builtin_servers(tmp.path()).unwrap();

    assert!(seeded.is_empty(), "a malformed config must seed nothing");
    assert_eq!(
        std::fs::read(&claude_json).unwrap(),
        malformed,
        "the file must be byte-identical — no rename, no write"
    );
    // `read_config` (the `tm mcp` path) renames to a timestamped `.corrupt`
    // sibling. Seeding runs unattended on every launch, so it must not.
    let strays: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != ".claude.json")
        .collect();
    assert!(
        strays.is_empty(),
        "seeding must leave no siblings behind: {strays:?}"
    );
}

#[test]
fn seed_builtin_servers_declines_a_non_object_config() {
    let tmp = TempDir::new().unwrap();
    let claude_json = tmp.path().join(".claude.json");
    std::fs::write(&claude_json, b"[1, 2, 3]").unwrap();

    assert!(seed_builtin_servers(tmp.path()).unwrap().is_empty());
    assert_eq!(std::fs::read(&claude_json).unwrap(), b"[1, 2, 3]");
}

#[test]
fn seed_builtin_servers_declines_a_non_object_mcp_servers_map() {
    let tmp = TempDir::new().unwrap();
    let claude_json = tmp.path().join(".claude.json");
    // `mcp_servers_mut` (the `tm mcp` path) replaces this with `{}`, discarding
    // it. Seeding must decline instead — it is not entitled to destroy operator
    // state it merely failed to understand.
    let hand_edited = br#"{"mcpServers": ["trusty-mpm"]}"#;
    std::fs::write(&claude_json, hand_edited).unwrap();

    assert!(seed_builtin_servers(tmp.path()).unwrap().is_empty());
    assert_eq!(
        std::fs::read(&claude_json).unwrap(),
        hand_edited,
        "a non-object mcpServers must be left exactly as found"
    );
}

#[test]
fn seed_builtin_servers_creates_the_config_when_the_dir_is_absent() {
    let tmp = TempDir::new().unwrap();
    let config_dir = tmp.path().join("never").join("created");

    assert_eq!(seed_builtin_servers(&config_dir).unwrap(), all_builtins());
    assert!(config_dir.join(".claude.json").is_file());
}

#[test]
fn seed_builtin_servers_errors_when_claude_json_is_unreadable() {
    let tmp = TempDir::new().unwrap();
    // A directory where the file belongs: a read error that is neither
    // NotFound nor uid-dependent, so it reproduces for root too.
    std::fs::create_dir_all(tmp.path().join(".claude.json")).unwrap();

    let err = seed_builtin_servers(tmp.path()).unwrap_err().to_string();
    assert!(
        err.contains("failed to read"),
        "the read failure must be reported, got: {err}"
    );
    assert!(
        tmp.path().join(".claude.json").is_dir(),
        "an unreadable path must be left alone"
    );
}

// ─── #11795: the one-time removal of the review entry an older tm seeded ──

/// Write a `.claude.json` holding the three defaults plus `review` under
/// `trusty-review`, the shape a pre-#11795 seed left behind.
fn plant_review(config_dir: &std::path::Path, review: Value) {
    let mut servers = Map::new();
    for name in BUILTIN_MANAGED_MCP_SERVERS {
        servers.insert((*name).to_string(), builtin_server_entry(name).unwrap());
    }
    servers.insert(OPT_IN_BUILTIN_TRUSTY_REVIEW.to_string(), review);
    std::fs::create_dir_all(config_dir).unwrap();
    std::fs::write(
        config_dir.join(CLAUDE_JSON),
        serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": servers })).unwrap(),
    )
    .unwrap();
}

/// #11795: the exact old seed is removed once; a later opt-in survives.
///
/// Why: an upgraded host otherwise keeps starting review in every session.
/// What: plants the old seeded entry, seeds, and asserts it is gone and the
/// marker is written; then opts back in with the identical entry, seeds again,
/// and asserts the opt-in stays. Fails on the pre-#11795 build, whose seed
/// never removes an entry.
/// Test: itself.
#[test]
fn seed_removes_the_old_seeded_review_entry_once_11795() {
    let tmp = TempDir::new().unwrap();
    let review = OPT_IN_BUILTIN_TRUSTY_REVIEW;
    let canonical = builtin_server_entry(review).unwrap();
    plant_review(tmp.path(), canonical.clone());

    let seeded = seed_builtin_servers(tmp.path()).unwrap();

    assert!(seeded.is_empty(), "the three defaults were already present");
    assert!(
        !read_servers(tmp.path()).contains_key(review),
        "the entry an older tm seeded must be removed on upgrade"
    );
    assert!(tmp.path().join(REVIEW_UNSEED_MARKER).is_file());

    // The operator opts back in with the same bytes the old seed wrote.
    add_server(tmp.path(), review, canonical.clone()).unwrap();
    seed_builtin_servers(tmp.path()).unwrap();
    assert_eq!(
        read_servers(tmp.path()).get(review),
        Some(&canonical),
        "the removal runs once; a later opt-in must survive every launch"
    );
}

/// #11795: a review entry that differs from the old seed is the operator's.
///
/// Why: only the exact seeded copy is tm's to remove.
/// What: plants a review entry with an extra env var, seeds, and asserts the
/// entry is unchanged and the one-time check is recorded as done. Fails on the
/// pre-#11795 build, which writes no marker.
/// Test: itself.
#[test]
fn seed_keeps_a_review_entry_that_differs_from_the_old_seed_11795() {
    let tmp = TempDir::new().unwrap();
    let review = OPT_IN_BUILTIN_TRUSTY_REVIEW;
    let mut env = Map::new();
    env.insert("TRUSTY_REVIEW_MODEL".into(), Value::String("x".into()));
    let edited = build_stdio_entry(review, &strings(&["serve", "--stdio"]), &env);
    plant_review(tmp.path(), edited.clone());

    seed_builtin_servers(tmp.path()).unwrap();

    assert_eq!(
        read_servers(tmp.path()).get(review),
        Some(&edited),
        "an edited review entry must survive verbatim"
    );
    assert!(
        tmp.path().join(REVIEW_UNSEED_MARKER).is_file(),
        "the one-time check must be recorded even when it removes nothing"
    );
}

/// #11795: a review opt-in made through `tm mcp add` is never unseeded.
///
/// Why: the add can run before the first launch, or on an upgraded host where
/// the identical old seed is still present ("already present (no change)").
/// What: covers both cases on config dirs with no marker — a fresh dir, and
/// one holding the old seeded entry — adds review through [`add_server`] (the
/// user-scope `tm mcp add` write), runs the seed, and asserts the entry stays.
/// Fails on 4cb4a01bf0, where only the seed wrote the marker, so the seed
/// removed the opt-in.
/// Test: itself.
#[test]
fn add_review_before_the_first_seed_survives_the_seed_11795() {
    let review = OPT_IN_BUILTIN_TRUSTY_REVIEW;
    let canonical = builtin_server_entry(review).unwrap();

    let fresh = TempDir::new().unwrap();
    assert!(add_server(fresh.path(), review, canonical.clone()).unwrap());
    seed_builtin_servers(fresh.path()).unwrap();
    assert_eq!(
        read_servers(fresh.path()).get(review),
        Some(&canonical),
        "an opt-in added before the first launch must survive it"
    );

    let upgraded = TempDir::new().unwrap();
    plant_review(upgraded.path(), canonical.clone());
    assert!(
        !add_server(upgraded.path(), review, canonical.clone()).unwrap(),
        "the identical entry is already present, so nothing is written"
    );
    seed_builtin_servers(upgraded.path()).unwrap();
    assert_eq!(
        read_servers(upgraded.path()).get(review),
        Some(&canonical),
        "an opt-in confirmed on an upgraded host must survive the first launch"
    );
}

/// Point the review-unseed marker at a path whose parent does not exist, so
/// the marker reads as absent but cannot be written. A symlink, not a chmod,
/// so the arm holds when the suite runs as root.
#[cfg(unix)]
fn make_marker_unwritable(config_dir: &std::path::Path) {
    std::fs::create_dir_all(config_dir).unwrap();
    std::os::unix::fs::symlink(
        config_dir.join("missing-dir").join("marker"),
        config_dir.join(REVIEW_UNSEED_MARKER),
    )
    .unwrap();
}

/// #11795: an unwritable marker fails the seed and removes nothing.
///
/// Why: a removal with no marker would run again after a later opt-in and
/// delete the operator's byte-identical entry a second time.
/// What: plants the old seed, makes the marker unwritable, seeds, and asserts
/// an error naming the marker with the review entry still present. Fails on
/// db982596ad, which removed the entry and only logged the marker failure.
/// Test: itself.
#[cfg(unix)]
#[test]
fn seed_errors_and_keeps_review_when_the_marker_is_unwritable_11795() {
    let tmp = TempDir::new().unwrap();
    let review = OPT_IN_BUILTIN_TRUSTY_REVIEW;
    let canonical = builtin_server_entry(review).unwrap();
    plant_review(tmp.path(), canonical.clone());
    make_marker_unwritable(tmp.path());

    let err = seed_builtin_servers(tmp.path())
        .expect_err("a marker that cannot be written must fail the seed");

    assert!(
        format!("{err:#}").contains(REVIEW_UNSEED_MARKER),
        "the error must name the marker, got: {err:#}"
    );
    assert_eq!(
        read_servers(tmp.path()).get(review),
        Some(&canonical),
        "with no marker recorded, the removal must not happen"
    );
}

/// #11795: `tm mcp add trusty-review` fails when it cannot record the marker.
///
/// Why: an opt-in written without the marker is removed by the next seed.
/// What: makes the marker unwritable, adds review through [`add_server`], and
/// asserts an error with no review entry written. Fails on db982596ad, which
/// wrote the entry and only logged the marker failure.
/// Test: itself.
#[cfg(unix)]
#[test]
fn add_review_errors_when_the_marker_is_unwritable_11795() {
    let tmp = TempDir::new().unwrap();
    let review = OPT_IN_BUILTIN_TRUSTY_REVIEW;
    make_marker_unwritable(tmp.path());

    let result = add_server(tmp.path(), review, builtin_server_entry(review).unwrap());

    assert!(
        result.is_err(),
        "a marker that cannot be written must fail the add, got: {result:?}"
    );
    let config = tmp.path().join(CLAUDE_JSON);
    assert!(
        !config.exists() || !read_servers(tmp.path()).contains_key(review),
        "the entry must not be written without its marker"
    );
}

/// #11795: a marker that cannot be stat'ed means "do not unseed".
///
/// Why: an unknown marker state must never delete an operator's entry.
/// What: makes the marker a self-referencing symlink (stat fails with ELOOP,
/// not NotFound), plants the old seed, seeds, and asserts the review entry
/// stays and the seed still succeeds. Fails on db982596ad, whose `exists()`
/// read the stat error as "absent" and removed the entry.
/// Test: itself.
#[cfg(unix)]
#[test]
fn seed_skips_the_unseed_when_the_marker_is_unstatable_11795() {
    let tmp = TempDir::new().unwrap();
    let review = OPT_IN_BUILTIN_TRUSTY_REVIEW;
    let canonical = builtin_server_entry(review).unwrap();
    plant_review(tmp.path(), canonical.clone());
    let marker = tmp.path().join(REVIEW_UNSEED_MARKER);
    std::os::unix::fs::symlink(REVIEW_UNSEED_MARKER, &marker).unwrap();
    assert!(
        marker.try_exists().is_err(),
        "the fixture must be unstatable"
    );

    seed_builtin_servers(tmp.path()).expect("an unstatable marker skips only the unseed");

    assert_eq!(
        read_servers(tmp.path()).get(review),
        Some(&canonical),
        "an unknown marker state must not remove the entry"
    );
}

// ─── #7422: `tm mcp add --project` writes the project's own `.mcp.json` ────

/// A project with no `.mcp.json` gets one, holding just this server.
#[test]
fn add_project_server_creates_the_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let entry = build_stdio_entry("echo", &[], &Map::new());

    assert!(add_project_server(tmp.path(), "local-thing", entry).unwrap());

    let raw = std::fs::read_to_string(tmp.path().join(MCP_JSON)).unwrap();
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed["mcpServers"]["local-thing"]["command"], "echo");
}

/// A second add keeps the first; this file is usually git-tracked.
#[test]
fn add_project_server_preserves_other_servers() {
    let tmp = tempfile::TempDir::new().unwrap();
    add_project_server(
        tmp.path(),
        "first",
        build_stdio_entry("a", &[], &Map::new()),
    )
    .unwrap();
    add_project_server(
        tmp.path(),
        "second",
        build_stdio_entry("b", &[], &Map::new()),
    )
    .unwrap();

    let raw = std::fs::read_to_string(tmp.path().join(MCP_JSON)).unwrap();
    let parsed: Value = serde_json::from_str(&raw).unwrap();
    assert!(parsed["mcpServers"]["first"].is_object());
    assert!(parsed["mcpServers"]["second"].is_object());
}

/// Re-adding an identical entry reports no change and writes nothing.
#[test]
fn add_project_server_is_idempotent() {
    let tmp = tempfile::TempDir::new().unwrap();
    let entry = build_stdio_entry("echo", &[], &Map::new());
    assert!(add_project_server(tmp.path(), "x", entry.clone()).unwrap());
    assert!(!add_project_server(tmp.path(), "x", entry).unwrap());
}

/// A malformed `.mcp.json` is an error, never a silent overwrite — the file is
/// usually tracked, so replacing it would land in someone's commit.
#[test]
fn add_project_server_refuses_a_malformed_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join(MCP_JSON), "{ not json").unwrap();

    let err = add_project_server(tmp.path(), "x", build_stdio_entry("echo", &[], &Map::new()))
        .expect_err("a malformed project file must not be overwritten");

    assert!(
        err.to_string().contains("not valid JSON"),
        "the error must name the problem: {err}"
    );
}
