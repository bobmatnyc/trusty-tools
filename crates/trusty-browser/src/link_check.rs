//! `check`: proof that the broker, the extension and Chrome answer each other (#14847).
//!
//! Why: `grants` and `pairings` list a profile while its browser is closed, so
//! only a call that Chrome itself answers proves the connection.
//! What: [`prove`] attaches to one profile on `agent.sock` and selects the tab
//! id [`NO_TAB`], which does not exist. The extension asks Chrome for that tab
//! and Chrome says no, so `TabNotFound` is the success signal. The extension
//! refuses before it draws a banner, and no title or address comes back.
//! Then [`crate::versions`] names the loaded extension and the running broker;
//! an outdated one is told and is no failure (#14980).
//!
//! Effect on the grant: none in every normal answer. Two answers end it, as
//! they do for any agent's call, because it was already dead: the extension no
//! longer knows the grant (`UnknownGrant`), or the profile was paired anew
//! since (`GrantEnded`). The caller is told to click Connect.
//! Test: `tests/link_check.rs`.

use std::fmt;
use std::path::Path;

use crate::mcp_session::CodeSession;
use crate::pyjson::Json;
use crate::refusal::REPLY_TIMEOUT;
use crate::versions::{self, Extension, Running};

/// The largest tab id Chrome's API takes; no real tab has it.
pub const NO_TAB: i64 = i32::MAX as i64;

/// Why the connection was not proven; each message ends with the next action.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    /// Nothing usable on `agent.sock`.
    #[error(
        "The broker does not answer. Run `trusty-browser setup`. If macOS shows a Keychain dialog, choose Always Allow."
    )]
    BrokerUnreachable,
    /// No grant for the profile, or for any.
    #[error(
        "No grant: this profile is not connected. Open Trusty Browser in that Chrome profile and click Connect, then Allow."
    )]
    NoGrant,
    /// The grant stands, but no extension worker is connected.
    #[error(
        "The profile is disconnected: Chrome is closed or the extension is off. Open that Chrome profile and look at chrome://extensions, then run `trusty-browser check` again."
    )]
    Disconnected,
    /// The extension is connected but did not answer in time.
    #[error(
        "The extension did not answer in time. Run `trusty-browser check` again; if it repeats, reload Trusty Browser at chrome://extensions."
    )]
    NoReply,
    /// The extension does not know the question.
    #[error(
        "Chrome runs an older extension. Click Reload on Trusty Browser at chrome://extensions, then Connect."
    )]
    OldExtension,
    /// The grant was over; see the module text.
    #[error("The grant has ended. Open Trusty Browser in that Chrome profile and click Connect.")]
    GrantEnded,
    /// The profile is signed in to another Google account than the paired one.
    #[error(
        "The Google account of this Chrome profile changed. Sign in with the connected account, or click Connect for the new one."
    )]
    OtherAccount,
    /// Any other refusal, by its name.
    #[error(
        "The check was refused ({0}). Run `trusty-browser check` again; if it repeats, look at service.stderr.log in the state folder."
    )]
    Refused(String),
}

/// The cause behind a refusal frame.
fn cause(reply: &Json) -> LinkError {
    let text = |k: &str| reply.get(k).and_then(Json::as_str).unwrap_or("");
    match text("error") {
        "ServiceUnavailable" => LinkError::BrokerUnreachable,
        "NotConnected" => LinkError::NoGrant,
        "BrowserDisconnected" if text("reason") == REPLY_TIMEOUT => LinkError::NoReply,
        "BrowserDisconnected" => LinkError::Disconnected,
        "InvalidOperation" | "InvalidRequest" => LinkError::OldExtension,
        "GrantEnded" | "UnknownGrant" => LinkError::GrantEnded,
        "ProfileMismatch" | "IdentityMismatch" => LinkError::OtherAccount,
        other => LinkError::Refused(other.to_owned()),
    }
}

/// Prove the round trip to one connected profile.
///
/// Why: the one call that reaches Chrome and returns nothing about a page.
/// What: attach, `select` [`NO_TAB`], ask the extension's version, detach.
/// `TabNotFound` is success. A plain success means that a tab really has that id:
/// Chrome answered too, and the reply is dropped unread. What comes of the version
/// question does not change the proof.
/// Test: `a_connected_profile_is_proven_and_nothing_of_a_page_is_told`,
/// `each_failure_has_its_own_message`.
pub fn prove(state: &Path, profile: &str) -> Result<Extension, LinkError> {
    let mut session = CodeSession::new(state.join("agent.sock"));
    session.connect(Some(profile)).map_err(|r| cause(&r))?;
    let reply = session.call("select", vec![("tab", Json::Int(NO_TAB))]);
    let proof = match reply {
        Ok(_) => Ok(()),
        Err(r) if r.get("error").and_then(Json::as_str) == Some("TabNotFound") => Ok(()),
        Err(r) => Err(cause(&r)),
    };
    let extension = proof.map(|()| versions::extension(&mut session));
    session.disconnect();
    extension
}

/// The result for one profile; `Display` is the line a person reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// The profile's account, or its id when no grant names an account.
    pub who: String,
    /// The extension that answered, or why there is no proof.
    pub result: Result<Extension, LinkError>,
    /// The broker that answered; `None` when none did.
    pub broker: Option<Running>,
    /// The folder that Chrome loads holds this program's extension.
    pub folder: bool,
}

impl fmt::Display for Row {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.result {
            Ok(extension) => write!(
                f,
                "{}: connected. The broker, the extension and Chrome answered. {}",
                self.who,
                extension.told(self.folder && self.broker.as_ref().is_some_and(Running::set_up))
            )?,
            Err(e) => write!(f, "{}: not proven. {e}", self.who)?,
        }
        match &self.broker {
            Some(broker) => write!(f, " {broker}"),
            None => Ok(()),
        }
    }
}

/// Check `profile`, or each connected profile; never an empty list.
///
/// Why: with several profiles, one line for each says more than a question for an id.
/// What: the connected profiles come from `profiles` on `agent.sock`; none is one failed row.
/// Test: `several_profiles_are_each_checked`, `without_a_grant_the_check_fails`.
pub fn check(state: &Path, profile: Option<&str>) -> Vec<Row> {
    let folder = crate::assets::holds_own(state);
    let failed = |who: &str, e: LinkError, broker: Option<Running>| {
        vec![Row {
            who: who.to_owned(),
            result: Err(e),
            broker,
            folder,
        }]
    };
    let listed = CodeSession::new(state.join("agent.sock")).profiles();
    let reply = match listed {
        Ok(reply) => reply,
        Err(r) => return failed(profile.unwrap_or("Trusty Browser"), cause(&r), None),
    };
    let broker = versions::running(state);
    let listed = match reply.get("profiles") {
        Some(Json::Array(list)) => list.as_slice(),
        _ => &[],
    };
    let text = |row: &Json, k: &str| row.get(k).and_then(Json::as_str).map(str::to_owned);
    let rows: Vec<Row> = listed
        .iter()
        .filter_map(|g| Some((text(g, "profile")?, text(g, "email"))))
        .filter(|(id, _)| profile.is_none_or(|p| p == id))
        .map(|(id, email)| Row {
            result: prove(state, &id),
            who: email.unwrap_or(id),
            broker: Some(broker.clone()),
            folder,
        })
        .collect();
    if rows.is_empty() {
        return failed(
            profile.unwrap_or("Trusty Browser"),
            LinkError::NoGrant,
            Some(broker),
        );
    }
    rows
}

/// True when at least one profile was checked and every one answered.
pub fn proven(rows: &[Row]) -> bool {
    !rows.is_empty() && rows.iter().all(|r| r.result.is_ok())
}
