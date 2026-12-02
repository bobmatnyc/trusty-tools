//! #12028 P1c: the `technical_level.py` and `architect_config.py` recordings replay clean against the port.
//!
//! Both scripts are libraries. Each fixture directory holds the `driver.py`
//! that called the frozen module at record time; `examples/replay_port.rs`
//! mirrors each driver over `trusty_architect::technical_level` and
//! `trusty_architect::architect_config`.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use trusty_architect::replay::{Target, load, replay};

mod replay_support;

/// Replays every recording in `fixtures/replay/<script>` against
/// `replay_port <script>`; returns the sorted file names.
fn replay_all(script: &str) -> Vec<String> {
    replay_dir(script, &|_| script.to_owned())
}

/// Replays every recording in `fixtures/replay/<dir>` against `replay_port
/// <port(file name)>` (#12433: one directory, two ports); returns the sorted file names.
fn replay_dir(dir: &str, port: &dyn Fn(&str) -> String) -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/replay")
        .join(dir);
    let program = replay_support::build_example("replay_port");
    let parent = BTreeMap::from([("PATH".to_owned(), std::env::var("PATH").unwrap_or_default())]);
    let mut names = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let rec = load(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let target = Target {
            program: program.clone(),
            prefix: vec![port(&name)],
        };
        let found = replay(&rec, &target, &parent, Duration::from_secs(30)).unwrap();
        assert!(found.is_empty(), "{}: {found:?}", path.display());
        names.push(name);
    }
    names.sort();
    names
}

#[test]
fn technical_level_recordings_replay_clean_against_the_port() {
    assert_eq!(
        replay_all("technical_level"),
        [
            "bad-usage.json",
            "read-bad-format-env.json",
            "read-corrupt.json",
            "read-jsonl.json",
            "read-no-key.json",
            "read-no-store.json",
            "read-non-string.json",
            "read-set.json",
            "read-unknown-value.json",
            "read-wrong-format.json",
            "table.json",
            "values.json",
        ]
    );
}

#[test]
fn architect_config_recordings_replay_clean_against_the_port() {
    assert_eq!(
        replay_all("architect_config"),
        [
            "bad-json-bom.json",
            "bad-json-trailing-comma.json",
            "bad-json-unterminated.json",
            "bad-usage.json",
            "blank-file.json",
            "builder-slots-float.json",
            "cap-infinite.json",
            "cap-nan.json",
            "crlf-repos-not-object.json",
            "defaults-no-file.json",
            "env-empty-is-unset.json",
            "env-load-factor-nan.json",
            "env-load-factor-zero.json",
            "env-overrides.json",
            "env-port-not-integer.json",
            "env-port-out-of-range.json",
            "env-tailnet-bad.json",
            "full-file.json",
            "interval-zero.json",
            "override-file.json",
            "override-missing.json",
            "path-is-directory.json",
            "port-wrong-type.json",
            "repo-empty-slug.json",
            "repo-field-type.json",
            "tailnet-not-http.json",
            "top-not-object.json",
        ]
    );
}

/// #12433: `architect_config.py` from the bundled `python/trusty-architect/scripts`
/// (`source.txt` names the commit): install-path defaults, `schema_version`
/// and the `poll-interval|owner-name` command line (`cli-*`).
#[test]
fn architect_config_bundled_recordings_replay_clean_against_the_port() {
    let source = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/replay/architect_config_bundled/source.txt"),
    )
    .unwrap();
    assert!(
        source.contains("commit: 6ef3c3d5ada7955f6fab54f114d2a09b26fa525d\n"),
        "{source}"
    );
    let port = |name: &str| {
        if name.starts_with("cli-") {
            "architect_config_cli".to_owned()
        } else {
            "architect_config".to_owned()
        }
    };
    assert_eq!(
        replay_dir("architect_config_bundled", &port),
        [
            "cli-bad-usage.json",
            "cli-config-error.json",
            "cli-owner-name.json",
            "cli-poll-interval.json",
            "cli-unknown-name.json",
            "install-broken-but-decided.json",
            "install-env-relative.json",
            "install-env-tilde.json",
            "install-env.json",
            "install-file-relative.json",
            "install-file-unknown-key.json",
            "install-file.json",
            "schema-version.json",
        ]
    );
}
