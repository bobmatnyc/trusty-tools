//! #12298: `hooks::datg_wrap` replays the golden recorded from the frozen Architect `datg-hook.sh`.
//!
//! Why: the wrapper's contract is its stdout bytes, exit 0, the spill file and the environment the
//! verb sees, for every event; the port claims all four, case by case.
//! What: `tests/fixtures/datg_wrap/gen.py` ran `/bin/sh scripts/datg-hook.sh` from the Architect
//! scripts at freeze `a0c198320b5f20b01194ef8771a703a51ccd77e0` (2026-12-07; the script's last content
//! commit is `7f761d31c1`, 2026-11-17) in a temp checkout. The verb it shells to, the CHANGING
//! `datg.py` @ `ae391108b3` (2026-12-07), was replaced by the stub in the golden's `stubs`, and
//! `tmux` by a stub first on `PATH`; no tmux server and no ledger were touched. Each case is rebuilt
//! here in a temp dir with the same stubs, and the port runs with an environment made of `PATH`
//! (stub bin, then this process's `PATH` for `python3`, `sh` and `cat`) and the case's variables
//! only, so the user's environment never reaches the stub. Compared per case: stdout bytes, exit
//! code, the spill file (text, `"<dir>"` or none), the stub's argv, stdin and environment, and the
//! tmux argv. Needs `python3` and `/bin/sh` on the host.
//! Test: `datg_wrap_golden_replays_against_the_port`, `datg_wrap_golden_records_its_source`.
#![cfg(unix)]

mod golden_source;

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use golden_source::source_problems;
use serde_json::Value;
use trusty_architect::hooks::datg_wrap::{Context, SPILL, run};

type R = Result<(), Box<dyn std::error::Error>>;
type E = Box<dyn std::error::Error>;

/// Every golden case, in `gen.py` order (#12298).
const CASES: [&str; 52] = [
    "no-session-name",
    "name-arg-no-pane",
    "name-env-no-pane",
    "empty-pane-is-no-pane",
    "tmux-fails",
    "session-mismatch",
    "session-match-exports",
    "session-match-env-name",
    "session-arg-over-env",
    "session-trailing-newlines",
    "session-trailing-space",
    "empty-name-arg-falls-to-env",
    "empty-env-name-unfiltered",
    "project-arg",
    "project-env",
    "project-arg-over-env",
    "project-unset-keeps-inherited",
    "empty-output",
    "newline-only-output",
    "pretooluse-deny",
    "pretooluse-crlf",
    "stop-output",
    "non-json-output",
    "non-json-carriage-returns",
    "stub-exit-nonzero-with-output",
    "stub-exit-nonzero-no-output",
    "sessionstart-under-cap",
    "sessionstart-at-cap",
    "sessionstart-over-cap",
    "sessionstart-over-cap-non-ascii",
    "sessionstart-over-cap-ascii-escaped",
    "sessionstart-over-cap-other-keys",
    "sessionstart-crlf",
    "cap-override-lower",
    "cap-override-higher",
    "cap-override-empty",
    "cap-override-bad",
    "cap-override-lenient",
    "cap-override-negative",
    "cap-override-zero",
    "cap-override-huge",
    "spill-dir-missing",
    "spill-is-a-directory",
    "spill-overwrites-stale",
    "context-list-over-cap",
    "context-list-under-cap",
    "context-number",
    "sessionstart-no-context",
    "other-event-long-context",
    "top-level-list",
    "hook-output-not-object",
    "json-then-extra-data",
];

/// The frozen blob the golden must name (`git rev-parse <commit>:scripts/datg-hook.sh`).
const BLOBS: [(&str, &str); 1] = [("datg-hook.sh", "0e8ff703a5e69f0073903fafbaf4700297d81c10")];

fn golden() -> Result<Value, E> {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/datg_wrap/golden.json");
    Ok(serde_json::from_str(&std::fs::read_to_string(p)?)?)
}

fn text<'a>(v: &'a Value, what: &str) -> Result<&'a str, E> {
    v.as_str()
        .ok_or_else(|| format!("golden: {what} is not a string").into())
}

/// Writes `data` at `path`, parents made, with `mode`.
fn write(path: &Path, data: &str, mode: u32) -> R {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, data)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

/// The spill file after the run, as `gen.py` reads it.
fn spill_after(p: &Path) -> Result<Value, E> {
    Ok(if p.is_dir() {
        Value::String("<dir>".to_owned())
    } else if p.is_file() {
        Value::String(String::from_utf8(std::fs::read(p)?)?)
    } else {
        Value::Null
    })
}

#[test]
fn datg_wrap_golden_replays_against_the_port() -> R {
    let g = golden()?;
    let cases = g["cases"].as_array().ok_or("cases")?;
    // #12298: every case is pinned by name, so one dropped, filtered or added fails here.
    let names = cases
        .iter()
        .map(|c| c["name"].as_str().ok_or("name"))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(names, CASES, "the golden's case set changed");
    let host_path = std::env::var("PATH")?;
    for case in cases {
        let name = text(&case["name"], "name")?;
        let tmp = tempfile::tempdir()?;
        let (ck, bin) = (tmp.path().join("ck"), tmp.path().join("bin"));
        let scripts = ck.join("scripts");
        write(
            &scripts.join("datg.py"),
            text(&g["stubs"]["datg.py"], "stub")?,
            0o644,
        )?;
        write(
            &scripts.join("datg.out"),
            text(&case["datg"]["out"], "datg out")?,
            0o644,
        )?;
        write(
            &scripts.join("datg.exit"),
            &case["datg"]["exit"].to_string(),
            0o644,
        )?;
        write(&bin.join("tmux"), text(&g["stubs"]["tmux"], "stub")?, 0o755)?;
        write(
            &bin.join("tmux.out"),
            text(&case["tmux"]["out"], "tmux out")?,
            0o644,
        )?;
        write(
            &bin.join("tmux.exit"),
            &case["tmux"]["exit"].to_string(),
            0o644,
        )?;
        let spill = ck.join(SPILL);
        match text(&case["spill_setup"], "spill_setup")? {
            "dir" => std::fs::create_dir_all(ck.join(".trusty-mpm"))?,
            "isdir" => std::fs::create_dir_all(&spill)?,
            "stale" => write(&spill, text(&g["stubs"]["stale_spill"], "stale")?, 0o644)?,
            "missing" => {}
            other => return Err(format!("{name}: unknown spill setup {other}").into()),
        }
        let mut env = vec![("PATH".to_owned(), format!("{}:{host_path}", bin.display()))];
        for (k, v) in case["env"].as_object().ok_or("env")? {
            env.push((k.clone(), text(v, "env value")?.to_owned()));
        }
        let args = case["args"]
            .as_array()
            .ok_or("args")?
            .iter()
            .map(|a| text(a, "arg").map(str::to_owned))
            .collect::<Result<Vec<_>, _>>()?;
        let stdin = text(&case["stdin"], "stdin")?;
        let got = run(&Context {
            args: &args,
            env: &env,
            checkout: &ck,
            stdin: stdin.as_bytes(),
        });
        let want = text(&case["stdout"], "stdout")?;
        assert_eq!(
            String::from_utf8_lossy(&got.stdout),
            want,
            "{name}: stdout ({:?})",
            got.error
        );
        assert_eq!(got.stdout, want.as_bytes(), "{name}: stdout bytes");
        assert_eq!(
            Some(i64::from(got.exit)),
            case["exit"].as_i64(),
            "{name}: exit"
        );
        assert_eq!(spill_after(&spill)?, case["spill"], "{name}: spill file");
        let seen_p = ck.join(".stub").join("seen.json");
        let seen: Value = if seen_p.is_file() {
            serde_json::from_str(&std::fs::read_to_string(&seen_p)?)?
        } else {
            Value::Null
        };
        assert_eq!(seen, case["seen"], "{name}: what the verb saw");
        let argv_p = bin.join("tmux.argv");
        let argv = if argv_p.is_file() {
            Value::from(
                std::fs::read_to_string(&argv_p)?
                    .lines()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
        } else {
            Value::Null
        };
        assert_eq!(argv, case["tmux_argv"], "{name}: tmux argv");
    }
    Ok(())
}

#[test]
fn datg_wrap_golden_records_its_source() -> R {
    let g = golden()?;
    assert_eq!(source_problems(&g), Vec::<String>::new());
    for (script, blob) in BLOBS {
        assert_eq!(
            g["source"]["scripts"][script].as_str(),
            Some(blob),
            "{script} is not recorded at its frozen blob"
        );
    }
    Ok(())
}
