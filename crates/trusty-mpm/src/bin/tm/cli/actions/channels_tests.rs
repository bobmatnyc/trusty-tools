//! Parse tests for `tm channels routes` (#10119).

use clap::Parser as _;
use trusty_channels::policy::{Channel, MessageKind};

use crate::cli::{ChannelsAction, Cli, Command, RoutesAction};

fn routes(args: &[&str]) -> Result<RoutesAction, clap::Error> {
    let argv = ["tm", "channels", "routes"].iter().chain(args).copied();
    let cli = Cli::try_parse_from(argv)?;
    match cli.command {
        Some(Command::Channels {
            action: ChannelsAction::Routes { action },
        }) => Ok(action),
        other => panic!("expected tm channels routes, got {other:?}"),
    }
}

#[test]
fn cli_parses_channels_routes_10119() {
    assert!(matches!(routes(&["list"]), Ok(RoutesAction::List)));
    let add = routes(&[
        "add",
        "--project",
        "/p",
        "--channel",
        "slack",
        "--name",
        "bob-dm",
        "--recipient",
        "UABCDEFGH",
    ]);
    match add {
        Ok(RoutesAction::Add {
            project,
            channel,
            name,
            recipient,
            kinds,
        }) => {
            assert_eq!(project.as_deref(), Some(std::path::Path::new("/p")));
            assert_eq!(channel, Channel::Slack);
            assert_eq!(name, "bob-dm");
            assert_eq!(recipient, "UABCDEFGH");
            assert_eq!(kinds, vec![MessageKind::Question], "default kind");
        }
        other => panic!("expected add, got {other:?}"),
    }
    let remove = routes(&["remove", "--channel", "telegram", "--name", "x"]);
    assert!(
        matches!(remove, Ok(RoutesAction::Remove { channel: Channel::Telegram, ref name, project: None }) if name == "x"),
        "{remove:?}"
    );
    assert!(routes(&["add", "--channel", "irc", "--name", "a", "--recipient", "b"]).is_err());
    assert!(Cli::try_parse_from(["tm", "channels", "routes"]).is_err());
}
