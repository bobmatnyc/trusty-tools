//! `tm channels routes list|add|remove` (#10119).
//!
//! Why: the operator needs to see the routing table in effect and to
//! propose a change, which only takes effect once the owner approves its PR.
//! What: [`run`] calls `trusty_mpm::channels::route_edit`. `list` prints the
//! table; `add` and `remove` print the file written and the branch its PR
//! comes from. Every refusal is an error with the rule it broke.
//! Test: `cli_parses_channels_routes_10119`; the behaviour in
//! `channels::route_edit_tests`.

use std::path::PathBuf;

use anyhow::Context as _;
use trusty_mpm::channels::route_edit::{self, RouteAdd, RouteChange};

use crate::cli::{ChannelsAction, RoutesAction};

/// Dispatch `tm channels <action>`.
pub(crate) fn run(action: ChannelsAction) -> anyhow::Result<()> {
    let ChannelsAction::Routes { action } = action;
    let home = dirs::home_dir();
    // #10119: the log names who made the change.
    let who = std::env::var("USER").unwrap_or_else(|_| "unknown".into());
    let change = match action {
        RoutesAction::List => {
            print!("{}", route_edit::render(&route_edit::list(home)));
            return Ok(());
        }
        RoutesAction::Add {
            project,
            channel,
            name,
            recipient,
            kinds,
        } => {
            let req = RouteAdd {
                project: project_dir(project)?,
                channel,
                name,
                recipient,
                kinds,
            };
            route_edit::add(home.as_deref(), &who, &req)?
        }
        RoutesAction::Remove {
            project,
            channel,
            name,
        } => {
            let project = project_dir(project)?;
            route_edit::remove(home.as_deref(), &who, &project, channel, &name)?
        }
    };
    print_pending(&change);
    Ok(())
}

fn project_dir(project: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    match project {
        Some(p) => Ok(p),
        None => std::env::current_dir().context("cannot resolve the current directory"),
    }
}

fn print_pending(change: &RouteChange) {
    println!(
        "wrote {} ({} routes) on branch {}; logged.",
        change.file.display(),
        change.routes,
        change.branch
    );
    println!(
        "Not in effect: commit it and open a PR into {}; it takes effect once the owner merges it.",
        change.default_branch
    );
}
