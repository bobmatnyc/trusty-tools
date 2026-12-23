//! `architect_config.py poll-interval|owner-name`: one config value for a shell caller (#12433, bundled #11369).
//!
//! Why: a shell start path reads the poll cadence or the owner name through
//! the same loader every other caller uses, so a bad file fails it the same way.
//! What: [`run`] loads the config at `root` ([`super::load`]) and prints the
//! one value; a wrong argument count or name is `usage: <prog>
//! poll-interval|owner-name`, exit 2; a [`super::ConfigError`] is
//! `architect_config: <error>` on stderr, exit 2.
//! Test: `cli_prints_one_value_or_fails_with_exit_2` and the `cli-*`
//! recordings in `tests/fixtures/replay/architect_config_bundled`.

use std::path::Path;

use super::{Env, load};
use crate::spec_drift::Outcome;

/// The value names `_CLI` accepts, in the script's order.
pub const NAMES: [&str; 2] = ["poll-interval", "owner-name"];

/// Runs the command line; `prog` names the program in the usage line.
pub fn run(prog: &str, args: &[String], root: &Path, env: Env<'_>) -> Outcome {
    let fail = |stderr: String| Outcome {
        stdout: String::new(),
        stderr,
        code: 2,
    };
    let [name] = args else {
        return fail(format!("usage: {prog} {}\n", NAMES.join("|")));
    };
    if !NAMES.contains(&name.as_str()) {
        return fail(format!("usage: {prog} {}\n", NAMES.join("|")));
    }
    match load(root, env) {
        Ok(c) => Outcome {
            stdout: if name == "poll-interval" {
                format!("{}\n", c.poll_interval_s)
            } else {
                format!("{}\n", c.owner_name)
            },
            stderr: String::new(),
            code: 0,
        },
        Err(e) => fail(format!("architect_config: {e}\n")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_prints_one_value_or_fails_with_exit_2() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let h = root.to_string_lossy().into_owned();
        let env = move |k: &str| (k == "HOME").then(|| h.clone());
        std::fs::create_dir_all(root.join("local")).expect("mkdir");
        let file = root.join("local/architect.json");
        std::fs::write(&file, r#"{"poll_interval_s": 45, "owner_name": "Sample"}"#).expect("write");
        let a = |s: &str| vec![s.to_owned()];
        let got = run("p", &a("poll-interval"), root, &env);
        assert_eq!((got.stdout.as_str(), got.code), ("45\n", 0));
        let got = run("p", &a("owner-name"), root, &env);
        assert_eq!((got.stdout.as_str(), got.code), ("Sample\n", 0));
        let got = run("p", &a("bogus"), root, &env);
        assert_eq!(
            (got.stderr.as_str(), got.code),
            ("usage: p poll-interval|owner-name\n", 2)
        );
        std::fs::write(&file, r#"{"poll_interval_s": 0}"#).expect("write");
        let got = run("p", &a("poll-interval"), root, &env);
        assert_eq!(got.code, 2);
        assert!(
            got.stderr.starts_with("architect_config: ")
                && got
                    .stderr
                    .contains("poll_interval_s: must be a whole number"),
            "{}",
            got.stderr
        );
    }
}
