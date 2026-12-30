//! One per-palace grant, its verbs, and the reasons an issue is refused
//! (#14699).
//!
//! Why: a grant is the only way a session reaches a palace other than its
//! own, so its shape and every refusal must be a closed, named set.
//! What: [`Verb`], [`GrantVerbs`] (read, or read and write), [`Grant`], the
//! TTL cap [`MAX_GRANT_TTL`], [`parse_ttl`] for the CLI, and [`Refusal`].
//! Test: `scope::tests`.

use std::time::{Duration, SystemTime};

use crate::session_manager::ManagedSessionId;

/// The longest life a grant may have, whatever TTL the issuer asks for.
pub const MAX_GRANT_TTL: Duration = Duration::from_secs(8 * 60 * 60);

/// One verb a grant can carry, as the wire spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    /// Read the target palace.
    Read,
    /// Write the target palace.
    Write,
}

impl Verb {
    /// The verb named `wire` (`read` or `write`); `None` for anything else.
    pub fn parse(wire: &str) -> Option<Self> {
        match wire {
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            _ => None,
        }
    }
}

/// The verbs of one grant: `read`, or `read` and `write`.
///
/// Why: a write-only grant has no use and is refused, so the set is a flag.
/// Test: `verb_sets_parse_only_read_or_read_write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrantVerbs {
    write: bool,
}

impl GrantVerbs {
    /// Parse the wire list: `["read"]` or `["read","write"]`, in any order.
    ///
    /// What: an empty list, a duplicate, an unknown verb, or `write` without
    /// `read` is [`Refusal::InvalidVerbs`].
    /// Test: `verb_sets_parse_only_read_or_read_write`.
    pub fn parse(names: &[String]) -> Result<Self, Refusal> {
        let mut read = false;
        let mut write = false;
        for name in names {
            let slot = match Verb::parse(name) {
                Some(Verb::Read) => &mut read,
                Some(Verb::Write) => &mut write,
                None => return Err(Refusal::InvalidVerbs),
            };
            if *slot {
                return Err(Refusal::InvalidVerbs);
            }
            *slot = true;
        }
        if !read {
            return Err(Refusal::InvalidVerbs);
        }
        Ok(Self { write })
    }

    /// Whether this set allows `verb`.
    pub fn allows(self, verb: Verb) -> bool {
        match verb {
            Verb::Read => true,
            Verb::Write => self.write,
        }
    }

    /// The wire list.
    pub fn names(self) -> Vec<&'static str> {
        if self.write {
            vec!["read", "write"]
        } else {
            vec!["read"]
        }
    }
}

/// One live grant, held in tm's memory only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The grant's id, a fresh UUID.
    pub grant_id: String,
    /// The PM session that issued it.
    pub issuer: ManagedSessionId,
    /// The session it lets reach `palace_id`.
    pub grantee: ManagedSessionId,
    /// The palace it opens.
    pub palace_id: String,
    /// What the grantee may do there.
    pub verbs: GrantVerbs,
    /// When it was issued.
    pub issued_at: SystemTime,
    /// When it stops counting.
    pub expires_at: SystemTime,
}

impl Grant {
    /// Whether the grant still counts at `now`.
    pub fn live_at(&self, now: SystemTime) -> bool {
        now < self.expires_at
    }
}

/// Why a scope request was refused. Each one has its own wire code.
///
/// Test: `refusal_codes_are_distinct`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The socket reported no peer pid (HTTP, or a spawned task).
    NoPeer(String),
    /// The caller's process ancestry could not be read, or reached no
    /// registered session root.
    CallerUnbound(String),
    /// The caller's session is not a PM session.
    NotPm(&'static str),
    /// The grantee id names no bound, live session.
    GranteeNotBound,
    /// The target palace id is not a valid palace id.
    InvalidPalace,
    /// The verb list is not `read` or `read,write`.
    InvalidVerbs,
    /// The TTL is zero.
    InvalidTtl,
    /// No live grant with that id was issued by the caller.
    GrantNotFound,
    /// tm's scope state could not be read (a poisoned lock).
    Unavailable,
}

impl Refusal {
    /// The wire code, carried in the error frame's `data.error`.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoPeer(_) => "no_peer",
            Self::CallerUnbound(_) => "caller_unbound",
            Self::NotPm(_) => "not_pm_session",
            Self::GranteeNotBound => "grantee_not_bound",
            Self::InvalidPalace => "invalid_palace",
            Self::InvalidVerbs => "invalid_verbs",
            Self::InvalidTtl => "invalid_ttl",
            Self::GrantNotFound => "grant_not_found",
            Self::Unavailable => "scope_unavailable",
        }
    }

    /// Whether the refusal is about the caller's authority rather than the
    /// request's content.
    pub fn is_authority(&self) -> bool {
        matches!(
            self,
            Self::NoPeer(_) | Self::CallerUnbound(_) | Self::NotPm(_)
        )
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoPeer(why) => write!(f, "no kernel peer for this request: {why}"),
            Self::CallerUnbound(why) => {
                write!(f, "the caller belongs to no tm session: {why}")
            }
            Self::NotPm(kind) => write!(f, "only a PM session may do this; caller is {kind}"),
            Self::GranteeNotBound => f.write_str("the grantee is not a live, bound session"),
            Self::InvalidPalace => f.write_str("the target palace id is not a valid palace id"),
            Self::InvalidVerbs => f.write_str("verbs must be [\"read\"] or [\"read\",\"write\"]"),
            Self::InvalidTtl => f.write_str("ttl_secs must be at least 1"),
            Self::GrantNotFound => f.write_str("no live grant with that id was issued by you"),
            Self::Unavailable => f.write_str("tm's scope state is unavailable"),
        }
    }
}

/// Parse a CLI TTL: digits with an optional `s`, `m`, `h` or `d` suffix.
///
/// What: a bare number is seconds. Zero, an empty number, another suffix, or
/// an overflow is an `Err` naming the input.
/// Test: `ttl_parses_units_and_refuses_junk`.
pub fn parse_ttl(raw: &str) -> Result<u64, String> {
    let bad = || format!("invalid ttl {raw:?}: use e.g. 30m, 2h, 1d or 600");
    let raw = raw.trim();
    let (digits, unit) = match raw.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => (&raw[..i], c),
        _ => (raw, 's'),
    };
    let scale: u64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        _ => return Err(bad()),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let n: u64 = digits.parse().map_err(|_| bad())?;
    match n.checked_mul(scale) {
        Some(0) | None => Err(bad()),
        Some(secs) => Ok(secs),
    }
}
