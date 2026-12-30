//! `ta aws-sign-in status|start`: the owner's local surface for the
//! assistants' AWS sign-in (Db3).
//!
//! Why: the owner must see whether the assistants are signed in, read a
//! pending device code, and start a sign-in by hand under any `self_start`,
//! all without a model call.
//! What: `status` prints the session name, the settings, the token's expiry,
//! the board (lapse, pending code and page, last outcome, expected end) and
//! the last notices. It prints no token, secret, account id or start URL.
//! `start` runs [`SignInKeeper::start_by_owner`]: a pending code is printed;
//! otherwise a flow runs here, its code printed at this terminal and written
//! to the notice file, until it ends. [`process_keeper`] builds the keeper
//! the gate and this verb share from the process's `[aws_signin]` section.
//! Test: `super::tests::gate_tests::status_text_names_no_secret`.

use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use async_trait::async_trait;
use chrono::Duration;

use super::board::{Board, BoardStore};
use super::channel::{LocalNotices, Notice, OwnerChannel};
use super::flow::OwnerStart;
use super::keeper::{SignInKeeper, SystemClock, TokioSleeper};
use super::oidc::HttpSsoOidc;
use super::{SignInError, SignInSettings, isolation, settings, token_cache};

/// The usage line of the verb.
pub const USAGE: &str = "Usage: ta aws-sign-in status|start\n";

/// Run `ta aws-sign-in <args>`.
pub async fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("status") => {
            let (keeper, settings) = required_keeper()?;
            print!("{}", status_text(&keeper, &settings)?);
            Ok(())
        }
        Some("start") => {
            let (keeper, _) = required_keeper()?;
            match keeper.start_by_owner().await? {
                OwnerStart::Pending(flow) => println!(
                    "A sign-in is already waiting: open {} and approve code {}.",
                    flow.verification_uri.as_deref().unwrap_or("(starting)"),
                    flow.user_code.as_deref().unwrap_or("(starting)")
                ),
                OwnerStart::Ran(outcome) => println!("Sign-in ended: {outcome:?}"),
            }
            Ok(())
        }
        Some("-h" | "--help" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        _ => {
            eprint!("{USAGE}");
            bail!("`ta aws-sign-in` takes `status` or `start`")
        }
    }
}

fn required_keeper() -> Result<(Arc<SignInKeeper>, SignInSettings)> {
    let Some(settings) = settings::load_for_process()? else {
        bail!("no `[aws_signin]` section in the assistants' config.toml");
    };
    let echo: Arc<dyn OwnerChannel> = Arc::new(Echo);
    let Some(keeper) = process_keeper(Some(echo))? else {
        bail!("no `[aws_signin]` section in the assistants' config.toml");
    };
    Ok((keeper, settings))
}

/// The keeper for this process's `[aws_signin]` section; `None` without one.
pub fn process_keeper(
    extra: Option<Arc<dyn OwnerChannel>>,
) -> Result<Option<Arc<SignInKeeper>>, SignInError> {
    match settings::load_for_process()? {
        Some(settings) => keeper_for(&settings, extra).map(Some),
        None => Ok(None),
    }
}

/// The keeper for `settings`.
///
/// What: only the sign-in half is checked
/// ([`isolation::check_sign_in_process`]), so trouble with the inference key
/// never stops the owner's sign-in or `status`. Notices go to the local
/// notice file, and also to `extra` when given.
pub fn keeper_for(
    settings: &SignInSettings,
    extra: Option<Arc<dyn OwnerChannel>>,
) -> Result<Arc<SignInKeeper>, SignInError> {
    let isolated = isolation::check_sign_in_process(settings)?;
    let dir = BoardStore::dir_for_home(&isolated.home);
    let local: Arc<dyn OwnerChannel> = Arc::new(LocalNotices::in_dir(&dir));
    let channel = match extra {
        Some(extra) => Arc::new(Both(local, extra)) as Arc<dyn OwnerChannel>,
        None => local,
    };
    Ok(Arc::new(SignInKeeper {
        session: isolated.session,
        cache_file: isolated.cache_file,
        self_start: settings.self_start,
        session_hours: settings.session_hours,
        board: BoardStore::in_dir(dir),
        oidc: Arc::new(HttpSsoOidc::new()?),
        channel,
        clock: Arc::new(SystemClock),
        sleeper: Arc::new(TokioSleeper),
        last_flow: Mutex::new(None),
    }))
}

/// The status text; see the module doc.
/// Test: `super::tests::gate_tests::status_text_names_no_secret`.
pub fn status_text(
    keeper: &SignInKeeper,
    settings: &SignInSettings,
) -> Result<String, SignInError> {
    let board: Board = keeper.board.read()?;
    let token = token_cache::read(&keeper.cache_file)?;
    let mut out = format!(
        "session: {}\nprofile: {}\nself_start: {:?}\nsession_hours: {}\n",
        keeper.session.name, settings.profile, settings.self_start, settings.session_hours
    );
    let expiry = token.map_or_else(
        || "none cached".to_owned(),
        |t| token_cache::stamp(&t.expires_at),
    );
    out.push_str(&format!("token_expires_at: {expiry}\n"));
    if let Some(key) = &settings.key_profile {
        out.push_str(&format!(
            "inference: profile {} from key profile {key}; {} model(s) in scope\n",
            settings.profile,
            settings.models.len()
        ));
    }
    let state = if board.lapsed {
        "sign-in needed"
    } else {
        "signed in"
    };
    out.push_str(&format!("state: {state}\n"));
    if let Some(reason) = &board.lapse_reason {
        out.push_str(&format!("reason: {reason}\n"));
    }
    if let Some(start) = board.signed_in_at {
        let ends = start + Duration::hours(i64::from(settings.session_hours));
        out.push_str(&format!("expected_end: {}\n", token_cache::stamp(&ends)));
    }
    if let Some(flow) = &board.flow {
        out.push_str(&format!(
            "pending: open {} and approve code {} before {}\n",
            flow.verification_uri.as_deref().unwrap_or("(starting)"),
            flow.user_code.as_deref().unwrap_or("(starting)"),
            token_cache::stamp(&flow.expires_at)
        ));
    }
    if let Some(outcome) = board.last_outcome {
        out.push_str(&format!("last_flow: {outcome:?}\n"));
    }
    let notices = LocalNotices::in_dir(keeper.board.dir()).read_all()?;
    for line in notices.iter().rev().take(5).rev() {
        out.push_str(&format!(
            "notice {}: {}\n",
            token_cache::stamp(&line.at),
            line.notice.text()
        ));
    }
    Ok(out)
}

/// Two channels; the notice counts as delivered when the first takes it.
struct Both(Arc<dyn OwnerChannel>, Arc<dyn OwnerChannel>);

#[async_trait]
impl OwnerChannel for Both {
    async fn send(&self, notice: &Notice) -> Result<(), SignInError> {
        self.0.send(notice).await?;
        let _ = self.1.send(notice).await;
        Ok(())
    }
}

/// Prints each notice at the owner's terminal.
struct Echo;

#[async_trait]
impl OwnerChannel for Echo {
    async fn send(&self, notice: &Notice) -> Result<(), SignInError> {
        println!("{}", notice.text());
        Ok(())
    }
}
