//! Command-line interface for the `trusty-gworkspace-mcp` binary.
//!
//! Why: The binary was stdio-only (no arg parsing) and relied on the Python
//! CLI for onboarding. Issue #2631 adds native `setup` / `doctor` / `accounts`
//! subcommands so the crate stands alone. Crucially, invoking the binary with
//! NO subcommand must preserve today's behavior (run the stdio MCP server) so
//! existing `.mcp.json` wiring keeps working.
//! What: A clap-derived `Cli` whose `command` is optional. `dispatch` runs the
//! chosen subcommand; when `command` is `None` the caller falls through to the
//! MCP server. All subcommand output goes to stdout; logs stay on stderr.
//! Test: `no_subcommand_parses` and `parses_each_subcommand` verify the parser
//! contract; the handlers themselves are tested in their own modules.

pub mod accounts;
pub mod doctor;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

use crate::api::auth::TokenStorage;
use crate::api::auth::oauth::{
    DefaultMode, ScopePreset, flow, persist_profile_client, run_consent,
};

/// `trusty-gworkspace-mcp` — Google Workspace MCP server + onboarding CLI.
///
/// Why: One binary serves two roles — the MCP stdio server (no subcommand)
/// and the interactive management CLI (subcommands).
/// What: clap entry point; `command` is `None` for the server path.
/// Test: `no_subcommand_parses`.
#[derive(Debug, Parser)]
#[command(
    name = "trusty-gworkspace-mcp",
    about = "Google Workspace MCP server (run with no subcommand) + OAuth onboarding CLI",
    long_about = None,
    version
)]
pub struct Cli {
    /// Optional management subcommand; when omitted the MCP stdio server runs.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Top-level management subcommands.
///
/// Why: Groups the onboarding surface (`setup`, `doctor`, `accounts`) under a
/// single greppable enum.
/// What: Each variant maps to one handler in `dispatch`.
/// Test: `parses_each_subcommand`.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run interactive OAuth consent and mint a token into tokens.json.
    ///
    /// Default-profile behavior: if no default profile exists yet, the newly
    /// authorized profile automatically becomes it. If a default already
    /// exists, it is left alone (silently swapping it on a routine re-run
    /// would change which Google account MCP write-tools act against). Use
    /// `--make-default` to explicitly switch the default, or `--no-default`
    /// to guarantee it is never touched.
    Setup {
        /// Profile name to store the token under (default: `gworkspace-mcp`).
        #[arg(long)]
        profile: Option<String>,
        /// Do NOT mark this profile as the default, even if none exists yet.
        #[arg(long, conflicts_with = "make_default")]
        no_default: bool,
        /// Explicitly make this profile the default, displacing any existing
        /// one (a warning is printed naming the displaced profile).
        #[arg(long, conflicts_with = "no_default")]
        make_default: bool,
        /// Do NOT launch a browser; print the consent URL for you to open
        /// manually. Enables re-authenticating from a headless / in-session
        /// context (the loopback callback still captures the redirect).
        #[arg(long = "no-browser", visible_alias = "print-url")]
        no_browser: bool,
        /// Authorize this profile against a SPECIFIC OAuth client instead of
        /// the shared global one (issue #3518). Path to a JSON file — flat
        /// `{"client_id","client_secret"}` or Google's downloaded
        /// `installed`/`web` shape. Persisted to
        /// `~/.gworkspace-mcp/clients/<profile>.json` (0600) and reused on
        /// every future refresh for this profile.
        #[arg(long = "oauth-client", value_name = "PATH")]
        oauth_client: Option<PathBuf>,
        /// Request a named scope preset (readonly, readonly-calendar,
        /// personal) instead of the full default set; needs --profile.
        // #10746: ok-T20 read-only scope preset; #10873: needs --profile.
        // #13118: readonly-calendar preset.
        // #14744: `--help` lists each preset's scopes from the code, not by hand.
        #[arg(
            long,
            value_name = "PRESET",
            value_parser = parse_scope_preset,
            long_help = scopes_long_help()
        )]
        scopes: Option<ScopePreset>,
        /// Print the profile and the exact scopes this run would request,
        /// then exit: no browser, no network call, nothing written.
        // #14744: a reviewable listing before the owner signs in.
        #[arg(long)]
        dry_run: bool,
    },
    /// Check OAuth client credentials and token state.
    Doctor,
    /// Inspect and manage stored accounts.
    Accounts {
        #[command(subcommand)]
        action: AccountsAction,
    },
}

/// `accounts` sub-subcommands.
///
/// Why: Account management is naturally list/select/delete.
/// What: Maps to [`accounts`] module handlers.
/// Test: `parses_each_subcommand`.
#[derive(Debug, Subcommand)]
pub enum AccountsAction {
    /// List all authorized profiles.
    List,
    /// Set the default profile by name.
    Default {
        /// Profile name to make default.
        name: String,
    },
    /// Remove a profile from local storage (does not revoke Google's grant).
    Remove {
        /// Profile name to remove.
        name: String,
    },
}

/// clap value parser for `setup --scopes`, backed by the preset allow-list.
///
/// Why: The CLI and the `add_account` tool must refuse the same values.
/// What: Delegates to [`ScopePreset::parse`].
/// Test: `setup_scopes_readonly_parses`, `setup_unknown_scopes_preset_is_refused`.
// #10746: ok-T20 read-only scope preset
fn parse_scope_preset(value: &str) -> Result<ScopePreset, String> {
    ScopePreset::parse(Some(value)).map_err(|e| e.to_string())
}

// #14744: built from `ScopePreset::scopes`, so help cannot drift from the code.
/// The `--help` text for `setup --scopes`: every preset and its exact scopes.
///
/// Why: the owner reviews the scope set before consent (#14744).
/// What: one paragraph per [`ScopePreset::NAMES`] entry listing its scopes,
/// plus the `--profile` rule.
/// Test: `setup_help_lists_each_preset_scope`.
fn scopes_long_help() -> String {
    let mut text = String::from(
        "Request a named scope preset instead of the full default set. Any other \
         value is refused. Every preset requires a --profile other than \
         `gworkspace-mcp`, so the default profile keeps its full-scope token.\n",
    );
    for &name in ScopePreset::NAMES {
        // #14744: a name that fails to parse is shown as its error, never dropped.
        match ScopePreset::parse(Some(name)) {
            Ok(preset) => {
                text.push_str(&format!("\n{name}:\n"));
                for scope in preset.scopes() {
                    text.push_str(&format!("  {scope}\n"));
                }
            }
            Err(e) => text.push_str(&format!("\n{name}: {e}\n")),
        }
    }
    text
}

/// The `setup --dry-run` listing: target profile, preset and every scope.
///
/// Why: setting up a new host must be one exact, reviewable command (#14744).
/// What: resolves the profile through [`flow::consent_profile`], so a missing
/// or default profile is the same error the real run gives, never a listing
/// for the default. Then a header naming the profile, preset and scope count,
/// one line per scope, and a line saying nothing was opened or written.
/// Test: `dry_run_listing_is_the_exact_preset`,
/// `dry_run_personal_without_profile_is_refused`.
fn dry_run_listing(profile: Option<&str>, preset: ScopePreset) -> Result<String> {
    let profile = flow::consent_profile(profile, preset)?;
    let scopes = preset.scopes();
    let mut out = format!(
        "Dry run: setup would request {} scopes (preset '{}') for profile '{profile}', \
         then ask for browser consent once:\n",
        scopes.len(),
        preset.name()
    );
    for scope in scopes {
        out.push_str(&format!("  {scope}\n"));
    }
    out.push_str("No browser opened, no network call made, nothing written.");
    Ok(out)
}

/// Execute the parsed subcommand.
///
/// Why: Single dispatch point the binary calls when a subcommand is present.
/// What: Builds a default [`TokenStorage`] and routes to the matching handler.
/// `setup` runs the async consent flow; the rest are synchronous.
/// Test: Handlers are unit-tested in their modules; this wiring is exercised
/// end-to-end only for the non-network paths.
pub async fn dispatch(command: Command) -> Result<()> {
    let storage = TokenStorage::new();
    match command {
        Command::Setup {
            profile,
            no_default,
            make_default,
            no_browser,
            oauth_client,
            scopes,
            dry_run,
        } => {
            // #10746: ok-T20 read-only scope preset; no option keeps `Full`.
            let preset = scopes.unwrap_or_default();
            // #14744: the listing runs before any side effect (client copy,
            // browser, network, token write).
            if dry_run {
                println!("{}", dry_run_listing(profile.as_deref(), preset)?);
                return Ok(());
            }
            // #10873: a read-only consent without --profile is refused, before
            // any side effect, so it cannot replace the default profile's token.
            let profile = flow::consent_profile(profile.as_deref(), preset)?;
            if let Some(path) = &oauth_client {
                let target = persist_profile_client(&profile, path)?;
                println!(
                    "Using OAuth client from {} for profile '{profile}' (persisted to {}).",
                    path.display(),
                    target.display()
                );
            }
            let mode = if no_default {
                DefaultMode::Never
            } else if make_default {
                DefaultMode::Force
            } else {
                DefaultMode::Auto
            };
            let outcome = run_consent(&storage, &profile, mode, !no_browser, preset).await?;
            let suffix = if outcome.default_applied {
                " (default)"
            } else {
                ""
            };
            match &outcome.email {
                Some(email) => {
                    println!(
                        "Authorized {email} as profile '{}'{suffix}.",
                        outcome.profile
                    )
                }
                None => println!(
                    "Authorized profile '{}' (email could not be resolved){suffix}.",
                    outcome.profile
                ),
            }
            Ok(())
        }
        Command::Doctor => doctor::run(&storage).await,
        Command::Accounts { action } => match action {
            AccountsAction::List => accounts::list(&storage),
            AccountsAction::Default { name } => accounts::set_default(&storage, &name),
            AccountsAction::Remove { name } => accounts::remove(&storage, &name),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_subcommand_parses() {
        let cli = Cli::try_parse_from(["gworkspace-mcp"]).expect("parse");
        assert!(
            cli.command.is_none(),
            "bare invocation must leave command None so the MCP server runs"
        );
    }

    #[test]
    fn parses_each_subcommand() {
        let setup =
            Cli::try_parse_from(["gworkspace-mcp", "setup", "--profile", "work"]).expect("setup");
        assert!(matches!(
            setup.command,
            Some(Command::Setup {
                profile: Some(p),
                no_default: false,
                make_default: false,
                no_browser: false,
                oauth_client: None,
                scopes: None,
                dry_run: false,
            }) if p == "work"
        ));

        let doctor = Cli::try_parse_from(["gworkspace-mcp", "doctor"]).expect("doctor");
        assert!(matches!(doctor.command, Some(Command::Doctor)));

        let list = Cli::try_parse_from(["gworkspace-mcp", "accounts", "list"]).expect("list");
        assert!(matches!(
            list.command,
            Some(Command::Accounts {
                action: AccountsAction::List
            })
        ));

        let default = Cli::try_parse_from(["gworkspace-mcp", "accounts", "default", "work"])
            .expect("default");
        assert!(matches!(
            default.command,
            Some(Command::Accounts { action: AccountsAction::Default { name } }) if name == "work"
        ));

        let remove =
            Cli::try_parse_from(["gworkspace-mcp", "accounts", "remove", "work"]).expect("remove");
        assert!(matches!(
            remove.command,
            Some(Command::Accounts { action: AccountsAction::Remove { name } }) if name == "work"
        ));
    }

    #[test]
    fn setup_no_default_flag_parses() {
        let cli = Cli::try_parse_from(["gworkspace-mcp", "setup", "--no-default"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                profile: None,
                no_default: true,
                make_default: false,
                no_browser: false,
                oauth_client: None,
                scopes: None,
                dry_run: false,
            })
        ));
    }

    #[test]
    fn setup_make_default_flag_parses() {
        let cli =
            Cli::try_parse_from(["gworkspace-mcp", "setup", "--make-default"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                profile: None,
                no_default: false,
                make_default: true,
                no_browser: false,
                oauth_client: None,
                scopes: None,
                dry_run: false,
            })
        ));
    }

    #[test]
    fn setup_no_browser_flag_parses() {
        let cli = Cli::try_parse_from(["gworkspace-mcp", "setup", "--no-browser"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                no_browser: true,
                ..
            })
        ));
    }

    #[test]
    fn setup_print_url_alias_parses() {
        let cli = Cli::try_parse_from(["gworkspace-mcp", "setup", "--print-url"]).expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                no_browser: true,
                ..
            })
        ));
    }

    #[test]
    fn setup_no_default_and_make_default_are_mutually_exclusive() {
        let result =
            Cli::try_parse_from(["gworkspace-mcp", "setup", "--no-default", "--make-default"]);
        assert!(
            result.is_err(),
            "--no-default and --make-default must conflict"
        );
    }

    #[test]
    fn setup_oauth_client_flag_parses() {
        let cli = Cli::try_parse_from([
            "gworkspace-mcp",
            "setup",
            "--profile",
            "work",
            "--oauth-client",
            "/tmp/client.json",
        ])
        .expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                oauth_client: Some(p),
                ..
            }) if p.as_path() == std::path::Path::new("/tmp/client.json")
        ));
    }

    // #10746: ok-T20 read-only scope preset
    #[test]
    fn setup_scopes_readonly_parses() {
        let cli = Cli::try_parse_from(["gworkspace-mcp", "setup", "--scopes", "readonly"])
            .expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                scopes: Some(ScopePreset::ReadOnly),
                ..
            })
        ));
    }

    // #13118: readonly-calendar preset
    #[test]
    fn setup_scopes_readonly_calendar_parses() {
        let cli = Cli::try_parse_from(["gworkspace-mcp", "setup", "--scopes", "readonly-calendar"])
            .expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                scopes: Some(ScopePreset::ReadOnlyCalendar),
                ..
            })
        ));
    }

    // #14744: personal preset, --help listing and dry run.
    #[test]
    fn setup_scopes_personal_parses() {
        let cli = Cli::try_parse_from([
            "gworkspace-mcp",
            "setup",
            "--profile",
            "personal",
            "--scopes",
            "personal",
            "--dry-run",
        ])
        .expect("parse");
        assert!(matches!(
            cli.command,
            Some(Command::Setup {
                scopes: Some(ScopePreset::Personal),
                dry_run: true,
                ..
            })
        ));
    }

    /// Why: the owner reads the scope set in `--help` before consent.
    /// What: the long help names every preset and every one of its scopes,
    /// and never `gmail.settings.basic`, which no preset requests.
    /// Test: this test.
    #[test]
    fn setup_help_lists_each_preset_scope() {
        use clap::CommandFactory;
        let mut cmd = Cli::command();
        let help = cmd
            .find_subcommand_mut("setup")
            .expect("setup subcommand")
            .render_long_help()
            .to_string();
        for &name in ScopePreset::NAMES {
            assert!(help.contains(&format!("{name}:\n")), "{name}: {help}");
            for scope in ScopePreset::parse(Some(name)).expect("known").scopes() {
                assert!(help.contains(scope), "{name} {scope}: {help}");
            }
        }
        assert!(!help.contains("gmail.settings.basic"), "{help}");
        assert!(help.contains("--dry-run"), "{help}");
    }

    /// Why: the dry run is the reviewable form of the setup command.
    /// What: the listing names the profile and preset, lists exactly the
    /// preset's scopes (one per line), and omits `gmail.settings.basic`.
    /// Test: this test.
    #[test]
    fn dry_run_listing_is_the_exact_preset() {
        let out = dry_run_listing(Some("personal"), ScopePreset::Personal).expect("listing");
        assert!(
            out.contains("profile 'personal'") && out.contains("preset 'personal'"),
            "{out}"
        );
        let listed: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("  ")).collect();
        assert_eq!(listed, ScopePreset::Personal.scopes());
        assert!(!out.contains("gmail.settings.basic"), "{out}");
        assert!(out.contains("nothing written"), "{out}");
    }

    /// Why: a dry run without --profile must be refused like the real run,
    /// not fall back to listing the default profile.
    /// What: no, blank and default profile names each give the profile error
    /// and no listing.
    /// Test: this test.
    #[test]
    fn dry_run_personal_without_profile_is_refused() {
        for missing in [None, Some(""), Some("gworkspace-mcp")] {
            let err = dry_run_listing(missing, ScopePreset::Personal)
                .expect_err("missing profile must be refused")
                .to_string();
            assert!(err.contains("needs its own profile"), "{missing:?}: {err}");
        }
    }

    #[test]
    fn setup_unknown_scopes_preset_is_refused() {
        for bad in ["write", "https://www.googleapis.com/auth/drive", ""] {
            let err = Cli::try_parse_from(["gworkspace-mcp", "setup", "--scopes", bad])
                .expect_err("unknown preset must be refused");
            assert!(err.to_string().contains("unknown scope preset"), "{err}");
        }
    }
}
