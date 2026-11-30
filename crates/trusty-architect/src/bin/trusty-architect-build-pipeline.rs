//! `trusty-architect-build-pipeline`: the Build view pipeline as a command (#12284).
//!
//! Why: the parity harness and the replay tool call the port the way the
//! dashboard server will (W5b), without a server.
//! What: `trusty-architect-build-pipeline <input.json|-> --owner-label <label>
//! --runner-host <name> --runner-match <token>` prints `json.dumps(build_pipeline.pipeline(...))` of
//! the `{now, since, rows, events, ext}` input. A rig name not given as a
//! flag comes from the rig table (`local/rig.json`, See #12277) of the
//! Architect checkout at or above the working directory (#12073): the
//! owner label is the first `owner_handles` entry, the runner host is
//! `runner_name` and the match token its lower case. No checkout exits 1; a
//! name still empty, or no input, is a usage error (exit 2); an unreadable
//! input exits 1.
//! Test: `build_pipeline_bin_prints_the_golden`,
//! `build_pipeline_bin_takes_rig_names_from_the_checkout`.

use std::io::{Read, Write};
use std::process::ExitCode;

use trusty_architect::architect_config::load_rig;
use trusty_architect::build::{BuildRig, pipeline_json};
use trusty_architect::writers::checkout_from_cwd;

const USAGE: &str = "usage: trusty-architect-build-pipeline <input.json|-> --owner-label <label> --runner-host <name> --runner-match <token>\n";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (mut input, mut owner, mut host, mut token) = (None, None, None, None);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--owner-label" => owner = it.next(),
            "--runner-host" => host = it.next(),
            "--runner-match" => token = it.next(),
            _ if input.is_none() => input = Some(a),
            _ => input = None,
        }
    }
    let Some(input) = input else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    if owner.is_none() || host.is_none() || token.is_none() {
        // #12073, #12277: the missing names come from the checkout's rig table.
        let rig =
            match checkout_from_cwd("trusty-architect-build-pipeline", "; pass every rig flag")
                .map_err(|r| (r.stderr, r.code))
                .and_then(|(_, root)| {
                    load_rig(&root, &|k: &str| std::env::var(k).ok())
                        .map_err(|e| (format!("trusty-architect-build-pipeline: {e}\n"), 1))
                }) {
                Ok(rig) => rig,
                Err((msg, code)) => {
                    eprint!("{msg}");
                    return ExitCode::from(u8::try_from(code).unwrap_or(1));
                }
            };
        owner = owner.or_else(|| rig.owner_handles.first().cloned());
        host = host.or_else(|| Some(rig.runner_name.clone()));
        token = token.or_else(|| Some(rig.runner_name.to_lowercase()));
    }
    let (Some(owner_label), Some(runner_host), Some(runner_match)) = (owner, host, token) else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
    if [&owner_label, &runner_host, &runner_match]
        .iter()
        .any(|s| s.is_empty())
    {
        eprint!(
            "trusty-architect-build-pipeline: a rig name is empty (owner_handles, runner_name)\n{USAGE}"
        );
        return ExitCode::from(2);
    }
    let text = if input == "-" {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).map(|_| s)
    } else {
        std::fs::read_to_string(&input)
    };
    let text = match text {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read {input}: {e}");
            return ExitCode::from(1);
        }
    };
    match pipeline_json(
        &text,
        &BuildRig {
            owner_label,
            runner_host,
            runner_match,
        },
    ) {
        Ok(out) => {
            let _ = writeln!(std::io::stdout(), "{out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(1)
        }
    }
}
