//! The versions behind a connection: the loaded extension and the running broker (#14980).
//!
//! Why: after an upgrade Chrome can keep the old extension loaded and launchd
//! the old broker; the connection works, and nothing said so.
//! What: two questions, each new in this release. [`LINK_CHECK`] on
//! `agent.sock` goes through the broker to the extension, which answers the
//! `version_name` of the manifest Chrome loaded, which ends in the stamp of the
//! extension's files, and the `CODE_ID` of the code that runs. After an upgrade
//! with Chrome closed the manifest is new and the code is not, so both must match
//! (#15003). [`VERSION`] on `operator.sock` answers the broker's
//! version and its [`crate::build_id`]. An older extension or broker refuses the
//! question it does not know, which names it as older. Anything unclear is
//! unknown, and only an exact match is ever called current.
//! No page is asked. The extension's text is untrusted: its length and
//! characters are checked in the broker and again before it is printed.
//! Test: `tests/link_check.rs`; the unit tests below.

use std::fmt;
use std::io;
use std::path::Path;

use crate::broker::Core;
use crate::cli_operator::{exchange, reply_ok};
use crate::grants::Grant;
use crate::mcp_session::CodeSession;
use crate::pages_ops::{Ran, peer_of, send};
use crate::pyjson::Json;
use crate::refusal::Refusal;

/// The `agent.sock` op, and the worker op behind it, that answers the loaded version.
pub const LINK_CHECK: &str = "link_check";
/// The `operator.sock` op that answers the broker's version and build.
pub const VERSION: &str = "version";
/// This program's version.
pub const OWN: &str = env!("CARGO_PKG_VERSION");
/// Longest version text in bytes; `0.2.4+` and a 16-character stamp take 22.
const LONGEST: usize = 48;

/// A version text that may be relayed and printed.
///
/// What: 1 to [`LONGEST`] ASCII letters, digits, `.`, `-` and `+`, a digit first.
/// Test: `only_a_short_plain_version_is_read`.
fn text(value: Option<&Json>) -> Option<String> {
    let s = value.and_then(Json::as_str)?;
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+');
    let fits = s.len() <= LONGEST && s.starts_with(|c: char| c.is_ascii_digit());
    (fits && s.bytes().all(plain)).then(|| s.to_owned())
}

/// A `CODE_ID` of the extension: 16 lower-case hex digits; anything else is none (#15003).
///
/// Test: `only_a_whole_id_is_read`.
pub(crate) fn code(value: Option<&Json>) -> Option<&str> {
    let hex = |b: u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
    value
        .and_then(Json::as_str)
        .filter(|s| s.len() == 16 && s.bytes().all(hex))
}

/// The extension that Chrome has loaded, against the files this program installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Extension {
    /// It is the one this program installs.
    Current(String),
    /// It names another version or another stamp.
    Other(String),
    /// The manifest is the one this program installs, and the code that runs is not (#15003).
    OldCode(String),
    /// It does not know the question.
    Older,
    /// An older broker did not pass the question, or the code's id, on.
    Unasked,
    /// No usable answer.
    Unknown,
}

impl Extension {
    /// The sentence a person reads, with the action.
    ///
    /// Why: a reload ends the grant, and while the folder still holds the old files
    /// it loads the old extension again (#14980).
    /// What: `set_up` says that `setup` has nothing left to do; without it the
    /// action is `setup`, not the reload.
    /// Test: `a_reload_is_not_the_action_before_setup` in `tests/link_check.rs`.
    pub fn told(&self, set_up: bool) -> String {
        let action = if set_up {
            "click Reload on Trusty Browser at chrome://extensions, then Connect."
        } else {
            "run `trusty-browser setup` first."
        };
        match self {
            Extension::Current(v) => format!("Extension {v}: current."),
            Extension::Other(v) => {
                format!("Extension {v}: not the one this program installs; {action}")
            }
            Extension::OldCode(v) => format!(
                "Extension: older, Chrome still runs the earlier code under version {v}; {action}"
            ),
            Extension::Older => {
                format!("Extension: older, it cannot give its version; {action}")
            }
            Extension::Unasked => {
                "Extension: version not known, because the older broker cannot ask for it."
                    .to_owned()
            }
            Extension::Unknown => format!(
                "Extension: version not known. Run `trusty-browser check` again; if it repeats, {action}"
            ),
        }
    }
}

/// The broker that answers, against this program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Running {
    /// It is this build.
    Current(String),
    /// It names another version or another build.
    Other(String),
    /// The version is the same, and one side has no build id to compare.
    Unsure(String),
    /// It does not know the question.
    Older,
    /// No usable answer.
    Unknown,
}

impl Running {
    /// False when `setup` would restart this broker, or nothing shows that it would not.
    ///
    /// What: [`Running::Unsure`] is true, because no `setup` can make it more certain.
    pub(crate) fn set_up(&self) -> bool {
        matches!(self, Running::Current(_) | Running::Unsure(_))
    }
}

impl fmt::Display for Running {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const SETUP: &str = "run `trusty-browser setup`, which restarts it.";
        match self {
            Running::Current(v) => write!(f, "Broker {v}: current."),
            Running::Other(v) => write!(
                f,
                "Broker {v}: another build than this program ({OWN}); {SETUP}"
            ),
            Running::Unsure(v) => write!(
                f,
                "Broker {v}: the version of this program; whether it is the same build is not known."
            ),
            Running::Older => write!(f, "Broker: older, it cannot give its version; {SETUP}"),
            Running::Unknown => write!(
                f,
                "Broker: version not known. Run `trusty-browser check` again."
            ),
        }
    }
}

/// Ask the extension behind `session`, which has proven its connection.
///
/// What: never a failure, because an outdated extension is a working connection.
/// Only the version and the code's id together are current (#15003).
/// Test: `old_and_new_sides_work_together`, `an_outdated_extension_is_named_and_still_passes`,
/// `check_says_what_the_table_that_the_popup_shares_with_it_says`.
pub(crate) fn extension(session: &mut CodeSession) -> Extension {
    match session.call(LINK_CHECK, Vec::new()) {
        Ok(reply) => match text(reply.get("version")) {
            None => Extension::Unknown,
            Some(v) if Some(&v) != crate::assets::installed_version().as_ref() => {
                Extension::Other(v)
            }
            Some(v) => match (reply.get("code"), crate::assets::code_id()) {
                // This program's broker always sends the field, null for no usable id.
                (None, _) => Extension::Unasked,
                (id, Some(own)) if code(id) == Some(own.as_str()) => Extension::Current(v),
                _ => Extension::OldCode(v),
            },
        },
        Err(r) => match r.get("error").and_then(Json::as_str) {
            Some("InvalidOperation") => Extension::Older,
            // The broker's own word for an op it does not know.
            Some("InvalidRequest") => Extension::Unasked,
            _ => Extension::Unknown,
        },
    }
}

fn ask(state: &Path) -> io::Result<Json> {
    let frame = Json::object([("op", Json::from(VERSION))]);
    exchange(&state.join("operator.sock"), &frame)
}

/// Ask the broker on `state` which one it is.
///
/// Test: `old_and_new_sides_work_together`, `another_broker_is_never_current`.
pub(crate) fn running(state: &Path) -> Running {
    ask(state).map_or(Running::Unknown, |reply| {
        judged(&reply, crate::build_id::own().as_deref())
    })
}

/// What `reply` says to a program of [`OWN`] and build `own`.
fn judged(reply: &Json, own: Option<&str>) -> Running {
    if reply.get("ok") == Some(&Json::Bool(false)) {
        return Running::Older;
    }
    let Some(version) = text(reply.get("version")).filter(|_| reply_ok(reply)) else {
        return Running::Unknown;
    };
    let build = reply.get("build").and_then(Json::as_str);
    match (build, own) {
        _ if version != OWN => Running::Other(version),
        (Some(theirs), Some(own)) if theirs == own => Running::Current(version),
        (Some(_), Some(_)) => Running::Other(version),
        _ => Running::Unsure(version),
    }
}

/// Whether the broker on `state` says that it is the build in the file `exe`.
///
/// Why: a file's change time moves without a new build (#14980).
/// What: `None` for a broker that does not tell its build and for a file without one.
/// Test: `a_broker_of_the_same_build_is_not_restarted_for_a_new_file_time`,
/// `a_broker_of_another_build_is_restarted_whatever_its_start_time` in `tests/setup.rs`.
pub(crate) fn same_build(state: &Path, exe: &Path) -> Option<bool> {
    let want = crate::build_id::of_file(exe)?;
    let reply = ask(state).ok()?;
    Some(reply.get("build")?.as_str()? == want)
}

/// The broker's answer to [`VERSION`].
pub(crate) fn reply(core: &Core) -> Json {
    let build = core.build.as_deref().map_or(Json::Null, Json::from);
    Json::object([
        ("ok", Json::Bool(true)),
        ("version", Json::from(OWN)),
        ("build", build),
    ])
}

/// The broker's half of [`LINK_CHECK`]: ask the profile's worker, relay a checked version and
/// id, each null when it is none.
pub(crate) async fn loaded(core: &Core, grant: &Grant) -> Result<Ran, Refusal> {
    let peer = peer_of(core, grant)?;
    let result = send(core, grant, None, &peer, LINK_CHECK, Vec::new()).await?;
    let version = text(result.get("version")).map_or(Json::Null, Json::from);
    let id = code(result.get("code")).map_or(Json::Null, Json::from);
    let reply = Json::object([("ok", Json::Bool(true)), ("version", version), ("code", id)]);
    Ok((reply, None, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_short_plain_version_is_read() {
        let longest = "1".repeat(LONGEST);
        for good in [
            "0.2.4",
            "0.2.4+0123456789abcdef",
            "1.0.0-rc.1",
            longest.as_str(),
        ] {
            assert_eq!(text(Some(&Json::from(good))).as_deref(), Some(good));
        }
        let long = "1".repeat(LONGEST + 1);
        for bad in [
            "",
            "CANARY",
            "1 CANARY",
            "1\n2",
            "1\u{1b}[2J",
            "1\u{202e}",
            "1/2",
            "1@example.com",
            "1é",
            long.as_str(),
        ] {
            assert_eq!(text(Some(&Json::from(bad))), None, "{bad:?}");
        }
        assert_eq!(text(Some(&Json::Int(1))), None);
        assert_eq!(text(None), None);
    }

    #[test]
    fn only_a_whole_id_is_read() {
        let read = |s: &str| code(Some(&Json::from(s))).map(str::to_owned);
        assert_eq!(
            read("0123456789abcdef").as_deref(),
            Some("0123456789abcdef")
        );
        for bad in [
            "",
            "0123456789abcde",
            "0123456789abcdef0",
            "0123456789ABCDEF",
            "0123456789abcde\n",
            "0123456789abcdeg",
            "0123456789abcdé",
        ] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
        assert_eq!(code(Some(&Json::Int(1))), None);
        assert_eq!(code(None), None);
    }

    #[test]
    fn another_broker_is_never_current() {
        let told = |version: &str, build: Json| {
            Json::object([
                ("ok", Json::Bool(true)),
                ("version", Json::from(version)),
                ("build", build),
            ])
        };
        let own = OWN.to_owned();
        for (reply, mine, want) in [
            (
                told(OWN, Json::from("aa")),
                Some("aa"),
                Running::Current(own.clone()),
            ),
            // The same version number and another build.
            (
                told(OWN, Json::from("bb")),
                Some("aa"),
                Running::Other(own.clone()),
            ),
            (
                told("0.0.1", Json::from("aa")),
                Some("aa"),
                Running::Other("0.0.1".to_owned()),
            ),
            (
                told(OWN, Json::Null),
                Some("aa"),
                Running::Unsure(own.clone()),
            ),
            (told(OWN, Json::from("aa")), None, Running::Unsure(own)),
            (told(OWN, Json::Null), None, Running::Unsure(OWN.to_owned())),
            (
                told("CANARY", Json::from("aa")),
                Some("aa"),
                Running::Unknown,
            ),
            (
                Refusal::new("RevokeFailed").response(),
                Some("aa"),
                Running::Older,
            ),
            (Json::Null, Some("aa"), Running::Unknown),
        ] {
            let got = judged(&reply, mine);
            assert_eq!(got, want, "{reply:?}");
            let current = matches!(got, Running::Current(_));
            assert_eq!(got.to_string().contains(": current."), current, "{got}");
        }
    }
}
