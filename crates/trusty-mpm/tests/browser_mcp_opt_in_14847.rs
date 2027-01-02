//! #14847: `tm install` and `tm fleet init` connect the trusty-browser MCP
//! server only on `tm install --install-mcp-servers`.
//!
//! Why: both commands registered a present trusty-browser unasked. The unit
//! tests in `auto_setup_tests.rs` cover the step; only the built binary proves
//! which choice each command passes to it.
//! What: runs `tm` under a scratch `$HOME` and `$CARGO_HOME`. The browser
//! binary there is a stub, so no run reaches a real `cargo install` or `tctl`.
//! Test: `cargo test -p trusty-mpm --test integration browser_mcp_opt_in_14847::`.

use std::path::PathBuf;

use serde_json::{Value, json};
use trusty_common::install_paths::TOOLS_DIR_NAME;

use crate::common;

const BROWSER: &str = "trusty-browser-mcp";
const COMPUTER: &str = "trusty-computer-mcp";
const INSTALL: &[&str] = &["install"];
const INSTALL_OPT_IN: &[&str] = &["install", "--install-mcp-servers"];
const FLEET_INIT: &[&str] = &["fleet", "init", "--no-launch"];

/// A scratch home whose `$CARGO_HOME/bin` holds stubs for `bins`.
struct Host {
    home: tempfile::TempDir,
    tmux: tempfile::TempDir,
}

impl Host {
    fn new(bins: &[&str]) -> Self {
        let home = tempfile::tempdir().expect("home");
        let tmux = tempfile::Builder::new()
            .prefix("tmb")
            .tempdir_in("/tmp")
            .expect("tmux dir");
        common::write_disk_threshold(home.path(), 100);
        let host = Self { home, tmux };
        std::fs::create_dir_all(host.bin("")).expect("cargo bin");
        std::fs::create_dir_all(host.config().parent().expect("parent")).expect("config dir");
        for b in bins {
            std::fs::write(host.bin(b), "#!/bin/sh\n").expect("stub");
        }
        host
    }

    fn bin(&self, name: &str) -> PathBuf {
        self.home.path().join("cargo-home/bin").join(name)
    }

    /// The managed `.claude.json` that `tm mcp add` writes.
    fn config(&self) -> PathBuf {
        self.home
            .path()
            .join(TOOLS_DIR_NAME)
            .join("trusty-mpm/claude-config/.claude.json")
    }

    /// The registered entry of `name`.
    fn entry(&self, name: &str) -> Option<Value> {
        let text = std::fs::read_to_string(self.config()).ok()?;
        let root: Value = serde_json::from_str(&text).expect("valid config");
        root["mcpServers"].get(name).cloned()
    }

    /// Run `tm <args>` with the auto-setup on; its trimmed stdout lines.
    fn tm(&self, args: &[&str]) -> Vec<String> {
        let mut cmd = common::tm_command_in(self.home.path());
        for key in trusty_mpm::core::claude_env_scrub::INHERITED_SESSION_MARKERS {
            cmd.env_remove(key);
        }
        let out = cmd
            .args(args)
            .env_remove("TM_SKIP_MCP_AUTO_SETUP")
            .env("CARGO_HOME", self.home.path().join("cargo-home"))
            .env("TMUX_TMPDIR", self.tmux.path())
            .env_remove("TMUX_SOCKET")
            .env("TRUSTY_MPM_ALLOW_HOST_STATE", "1")
            .output()
            .expect("spawn tm");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success() && stdout.contains("MCP servers"),
            "{args:?}: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout.lines().map(|l| l.trim().to_owned()).collect()
    }
}

/// The one line that starts with `name`.
fn row<'a>(lines: &'a [String], name: &str) -> &'a str {
    let prefix = format!("{name}: ");
    let rows: Vec<&String> = lines.iter().filter(|l| l.starts_with(&prefix)).collect();
    assert_eq!(rows.len(), 1, "one {name} line: {lines:#?}");
    rows[0]
}

/// Without the flag a present browser is not registered, one line names the
/// command that connects it, and that command does.
#[test]
fn a_present_browser_is_connected_only_by_the_opt_in_flag() {
    for args in [INSTALL, FLEET_INIT] {
        let host = Host::new(&[BROWSER]);
        let lines = host.tm(args);
        assert_eq!(host.entry(BROWSER), None, "{args:?} registered it unasked");
        let line = row(&lines, BROWSER);
        assert!(line.contains("browser tools are not connected"), "{line}");
        let command = line.split('`').nth(1).expect("a quoted command");
        let words: Vec<&str> = command.split(' ').collect();
        assert_eq!(words[0], "tm", "{line}");

        let lines = host.tm(&words[1..]);
        assert_eq!(&words[1..], INSTALL_OPT_IN, "{line}");
        let entry = host.entry(BROWSER).expect("the printed command connects");
        assert_eq!(entry["command"], json!(host.bin(BROWSER)));
        assert!(
            lines.contains(&format!("{BROWSER}: installed; registered")),
            "{lines:#?}"
        );
    }
}

/// An existing entry tm did not write survives every command byte for byte.
/// #11795: tm's exact entry survives only once the opt-in recorded it.
#[test]
fn an_existing_browser_entry_is_never_changed() {
    let host = Host::new(&[BROWSER]);
    let other = json!({"type": "stdio", "command": "/opt/mine", "args": ["--x"], "note": 1});
    for entry in [other, Value::Null] {
        let config = json!({"oauth": "keep", "mcpServers": {BROWSER: entry}}).to_string();
        for args in [INSTALL, INSTALL_OPT_IN, FLEET_INIT] {
            std::fs::write(host.config(), &config).expect("seed config");
            let lines = host.tm(args);
            assert_eq!(
                std::fs::read_to_string(host.config()).expect("config"),
                config,
                "{args:?}"
            );
            let text = lines.join("\n");
            assert!(text.contains("NOT changed"), "{args:?}: {text}");
            assert!(!text.contains("not connected"), "{args:?}: {text}");
        }
    }
    // #11795: without the opt-in record, tm's exact entry is an older tm's.
    // A fresh home: the `INSTALL_OPT_IN` runs above recorded the opt-in.
    let host = Host::new(&[BROWSER]);
    let same = json!({"type": "stdio", "command": host.bin(BROWSER), "args": []});
    let config = json!({"oauth": "keep", "mcpServers": {BROWSER: same}}).to_string();
    for args in [INSTALL, FLEET_INIT] {
        std::fs::write(host.config(), &config).expect("seed config");
        let lines = host.tm(args);
        assert_eq!(host.entry(BROWSER), None, "{args:?}");
        let text = std::fs::read_to_string(host.config()).expect("config");
        let root: Value = serde_json::from_str(&text).expect("valid config");
        assert_eq!(root["oauth"], "keep", "{args:?}");
        let line = row(&lines, BROWSER);
        assert!(line.contains("removed the user-scope entry tm wrote"), "{line}");
    }
    // The opt-in records it; no later command changes it.
    for args in [INSTALL_OPT_IN, INSTALL, FLEET_INIT] {
        std::fs::write(host.config(), &config).expect("seed config");
        let lines = host.tm(args);
        assert_eq!(
            std::fs::read_to_string(host.config()).expect("config"),
            config,
            "{args:?}"
        );
        let text = lines.join("\n");
        assert!(text.contains("already registered"), "{args:?}: {text}");
        assert!(!text.contains("not connected"), "{args:?}: {text}");
    }
}

/// `config` is reported as a failure and stays byte-identical under `args`.
fn assert_failed_and_untouched(host: &Host, config: &str, args: &[&str]) {
    std::fs::write(host.config(), config).expect("seed config");
    let lines = host.tm(args);
    let line = row(&lines, BROWSER);
    assert!(
        line.contains("registration FAILED"),
        "{args:?} {config}: {line}"
    );
    assert!(!line.contains("not connected"), "{args:?}: {line}");
    let after = std::fs::read(host.config()).expect("config still there");
    assert_eq!(after, config.as_bytes(), "{args:?} {config}");
}

const NOT_JSON: &str = "{ not json, oauth: secret";

/// A config that cannot be parsed is a failure and stays where it is.
#[test]
fn a_malformed_config_is_a_failure_and_is_left_in_place() {
    for args in [INSTALL, INSTALL_OPT_IN, FLEET_INIT] {
        assert_failed_and_untouched(&Host::new(&[BROWSER]), NOT_JSON, args);
    }
}

/// The same without a browser binary. `--install-mcp-servers` would build it
/// here, so `auto_setup_tests.rs` covers that case with a fake cargo.
#[test]
fn a_malformed_config_is_a_failure_without_the_binary_too() {
    for args in [INSTALL, FLEET_INIT] {
        assert_failed_and_untouched(&Host::new(&[]), NOT_JSON, args);
    }
}

/// An `mcpServers` that is no object is a malformed config, never "no entry".
#[test]
fn a_non_object_mcp_servers_is_a_failure_and_is_left_in_place() {
    let host = Host::new(&[BROWSER]);
    for value in [r#""x""#, "[]", "1", "null"] {
        let config = format!(r#"{{"oauth":"keep","mcpServers":{value}}}"#);
        for args in [INSTALL, INSTALL_OPT_IN, FLEET_INIT] {
            assert_failed_and_untouched(&host, &config, args);
        }
    }
}

/// An absent browser keeps its skip row. #11795: trusty-computer is never
/// registered at user scope, with or without the flag.
#[test]
fn an_absent_browser_and_the_other_server_behave_as_before() {
    for args in [INSTALL, FLEET_INIT] {
        let host = Host::new(&[COMPUTER]);
        let lines = host.tm(args);
        let line = row(&lines, BROWSER);
        assert!(line.contains("skipped: cargo install not run"), "{line}");
        assert!(line.ends_with("not registered (binary missing)"), "{line}");
        assert_eq!(host.entry(BROWSER), None);
        assert_eq!(host.entry(COMPUTER), None, "{args:?}: at user scope");
        let line = row(&lines, COMPUTER);
        assert!(
            line.starts_with(&format!("{COMPUTER}: installed; not registered at user scope")),
            "{line}"
        );
    }
    let host = Host::new(&[BROWSER, COMPUTER]);
    host.tm(INSTALL_OPT_IN);
    assert!(host.entry(BROWSER).is_some());
    assert_eq!(host.entry(COMPUTER), None, "the opt-in registered it");
}
