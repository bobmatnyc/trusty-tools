//! `trusty-architect-build-pipeline`: the Build view pipeline as a command (#12284).
//!
//! Why: the parity harness and the replay tool call the port the way the
//! dashboard server will (W5b), without a server.
//! What: `trusty-architect-build-pipeline <input.json|-> --owner-label <label>
//! --runner-host <name> --runner-match <token>` prints `json.dumps(build_pipeline.pipeline(...))` of
//! the `{now, since, rows, events, ext}` input. The rig names are required
//! (See #12277); a usage error exits 2, an unreadable input exits 1.
//! Test: `build_pipeline_bin_prints_the_golden`,
//! `build_pipeline_bin_requires_every_rig_flag`.

use std::io::{Read, Write};
use std::process::ExitCode;

use trusty_architect::build::{BuildRig, pipeline_json};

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
    // #12284: every rig name is a flag; none is read from a checkout (the
    // script has no CLI and hard-codes them).
    let (Some(input), Some(owner_label), Some(runner_host), Some(runner_match)) =
        (input, owner, host, token)
    else {
        eprint!("{USAGE}");
        return ExitCode::from(2);
    };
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
