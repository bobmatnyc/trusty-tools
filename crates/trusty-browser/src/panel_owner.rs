//! #13300: the panel's owner decision, behind one seam.
//!
//! Why: a panel row is marked `owner: true` only when the paired profile's email
//! is the one address in the local owner list; every doubt must read as "not the
//! owner". A later Touch ID step (#12975) wraps this seam without touching callers.
//! What: [`OwnerGate::is_owner`] takes an [`OwnerQuery`] and answers a bool;
//! [`ConfigOwnerGate`] is the production gate. The owner list is an
//! [`OwnerList`]: a parsed single address, or `Corrupt` for anything else.
//! Test: `owner_gate_fails_closed`, plus the socket-level
//! `a_non_owner_email_writes_owner_false` and `a_corrupt_owner_list_writes_owner_false`
//! in `tests/panel_broker.rs`.

use crate::casefold::casefold;

/// The configured owner list, as parsed from `panel.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerList {
    /// Exactly one non-empty address.
    One(String),
    /// Present but not exactly one well-formed address.
    Corrupt,
}

/// Everything the owner decision may look at.
#[derive(Debug, Clone, Copy)]
pub struct OwnerQuery<'a> {
    /// The request came on a port that finished the pairing handshake.
    pub port_active: bool,
    /// The paired email of that port (case-folded by the pairing row).
    pub paired_email: &'a str,
    /// The configured owner list.
    pub owners: &'a OwnerList,
}

/// The owner decision. An implementation must answer `false` on any doubt.
pub trait OwnerGate: Send + Sync {
    /// `true` only when the request is the owner's.
    fn is_owner(&self, query: &OwnerQuery<'_>) -> bool;
}

/// The production gate: the paired email equals the one configured owner.
#[derive(Debug, Default, Clone, Copy)]
pub struct ConfigOwnerGate;

impl OwnerGate for ConfigOwnerGate {
    /// Why: the owner flag is what the Architect's verifier trusts after attestation.
    /// What: false for an inactive port, an empty email, or a corrupt list; else
    /// the case-folded paired email equals the case-folded owner address.
    /// Test: `owner_gate_fails_closed`.
    fn is_owner(&self, query: &OwnerQuery<'_>) -> bool {
        if !query.port_active || query.paired_email.is_empty() {
            return false;
        }
        match query.owners {
            OwnerList::One(owner) => {
                !owner.is_empty() && casefold(owner) == casefold(query.paired_email)
            }
            OwnerList::Corrupt => false,
        }
    }
}

/// Parse the `owner_emails` value: exactly one string holding one `@`, else `Corrupt`.
pub fn parse_owner_list(value: &serde_json::Value) -> OwnerList {
    match value.as_array().map(Vec::as_slice) {
        Some([serde_json::Value::String(s)])
            if !s.trim().is_empty() && s.matches('@').count() == 1 && s.trim() == s =>
        {
            OwnerList::One(s.clone())
        }
        _ => OwnerList::Corrupt,
    }
}
