//! The options every constructor of the shared git helper must carry.
//! Test: this file IS the test module.

use std::path::Path;
use std::process::Command;

use super::{command, command_in, command_with, tokio_command, tokio_command_in};

fn argv(cmd: &Command) -> Vec<String> {
    cmd.get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Every constructor passes `-c safe.bareRepository=explicit` before `-C` and
/// before the subcommand, so no config file can outrank it.
#[test]
fn every_constructor_requires_an_explicit_bare_repository() {
    let dir = Path::new("/tmp/example-repo");
    let built = [
        ("command", argv(&command())),
        ("command_with", argv(&command_with("other-git"))),
        ("command_in", argv(&command_in(dir))),
        ("tokio_command", argv(tokio_command().as_std())),
        ("tokio_command_in", argv(tokio_command_in(dir).as_std())),
    ];
    let without: Vec<&str> = built
        .iter()
        .filter(|(_, args)| {
            let options = args.split(|a| a == "-C").next().unwrap_or_default();
            !options
                .windows(2)
                .any(|w| w[0] == "-c" && w[1] == "safe.bareRepository=explicit")
        })
        .map(|(name, _)| *name)
        .collect();
    assert_eq!(without, Vec::<&str>::new(), "argv: {built:?}");
}
