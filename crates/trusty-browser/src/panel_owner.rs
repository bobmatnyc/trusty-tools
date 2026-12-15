//! #13300: the panel's owner decision, behind one seam.
//!
//! Why: a panel row is marked `owner: true` only when the paired profile's email
//! is an address in the local owner list; every doubt must read as "not the
//! owner". A later Touch ID step (#12975) wraps this seam without touching callers.
//! What: [`OwnerGate::is_owner`] takes an [`OwnerQuery`] and answers a bool;
//! [`ConfigOwnerGate`] is the production gate. The owner list is an
//! [`OwnerList`]: one or more parsed addresses, or `Corrupt` for anything else.
//! Test: `owner_gate_fails_closed`, `owner_list_accepts_n_addresses`,
//! `owner_list_malformed_refuses_everyone`, plus the socket-level
//! `a_non_owner_email_writes_owner_false` and `a_corrupt_owner_list_writes_owner_false`
//! in `tests/panel_broker.rs`.

use crate::casefold::casefold;

/// The configured owner list, as parsed from `panel.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerList {
    /// One or more well-formed addresses, in file order (duplicates kept).
    Listed(Vec<String>),
    /// Present but empty, or holding any entry that is not a well-formed address.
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

/// The production gate: the paired email equals one of the configured owners.
#[derive(Debug, Default, Clone, Copy)]
pub struct ConfigOwnerGate;

impl OwnerGate for ConfigOwnerGate {
    /// Why: the owner flag is what the Architect's verifier trusts after attestation.
    /// What: false for an inactive port, an empty email, or a corrupt list; else
    /// the case-folded paired email equals the case-folded form of ANY listed address.
    /// Test: `owner_gate_fails_closed`, `owner_list_accepts_n_addresses`.
    fn is_owner(&self, query: &OwnerQuery<'_>) -> bool {
        if !query.port_active || query.paired_email.is_empty() {
            return false;
        }
        match query.owners {
            // #13300: owner list accepts N addresses (owner ruling Dum)
            OwnerList::Listed(owners) => {
                let paired = casefold(query.paired_email);
                owners
                    .iter()
                    .any(|owner| !owner.is_empty() && casefold(owner) == paired)
            }
            OwnerList::Corrupt => false,
        }
    }
}

/// One owner entry is well formed: a non-blank string with exactly one `@` and
/// no surrounding whitespace.
fn well_formed(s: &str) -> bool {
    !s.trim().is_empty() && s.matches('@').count() == 1 && s.trim() == s
}

/// Parse the `owner_emails` value.
///
/// Why: the owner may pair more than one profile (owner ruling Dum, #13300), and
/// a malformed list must never grant owner to anyone.
/// What: a non-empty JSON array whose every entry is a well-formed address string
/// is [`OwnerList::Listed`]; an empty array, a non-array, or any non-string or
/// malformed entry is [`OwnerList::Corrupt`]. Duplicates are kept as listed.
/// Test: `owner_list_accepts_n_addresses`, `owner_list_malformed_refuses_everyone`.
pub fn parse_owner_list(value: &serde_json::Value) -> OwnerList {
    // #13300: owner list accepts N addresses (owner ruling Dum)
    let Some(entries) = value.as_array().filter(|a| !a.is_empty()) else {
        return OwnerList::Corrupt;
    };
    let owners: Option<Vec<String>> = entries
        .iter()
        .map(|entry| match entry {
            serde_json::Value::String(s) if well_formed(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    owners.map_or(OwnerList::Corrupt, OwnerList::Listed)
}
