//! `secrets.header_sites`: the sites each key's value may be sent to as a
//! request header, per project (#14196).
//!
//! Why: trusty-browser puts a stored value into a request header. Without a
//! list the owner writes, an agent picks the site and a value goes anywhere.
//! What: `<owner>/<repo>` to key name to a list of exact origins, in the
//! account's own machine config. A malformed section, project or key entry
//! reads as empty, so it allows no site, and it never fails the load of the
//! rest of the machine config, which every other `secrets.*` call reads.
//! Test: `header_sites_config_table`.

use std::collections::BTreeMap;

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer, Serialize};

use super::scope::RemoteIdentity;
use crate::api::{OwnerName, RepoName, SecretKey, SiteOrigin};

/// The `secrets.header_sites` section.
///
/// Known limit: any process of the same user can edit
/// the file this comes from.
/// Test: `header_sites_config_table`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct HeaderSites(BTreeMap<String, BTreeMap<String, Vec<String>>>);

impl HeaderSites {
    /// Whether `key` of `project` may go to `origin`.
    ///
    /// What: project names compare in the canonical lowercased form, as
    /// `RemoteHostConfig::project_dir` compares them; the key name and the
    /// origin compare exactly. There is no wildcard: an entry that is not a
    /// [`SiteOrigin`] equals none.
    /// Test: `header_sites_config_table`.
    pub fn allows(&self, project: &RemoteIdentity, key: &SecretKey, origin: &SiteOrigin) -> bool {
        self.0
            .iter()
            .find(|(name, _)| names_project(name, project))
            .and_then(|(_, keys)| keys.get(key.as_str()))
            .is_some_and(|origins| origins.iter().any(|o| o == origin.as_str()))
    }
}

/// Whether `name` is `project`'s `<owner>/<repo>`.
fn names_project(name: &str, project: &RemoteIdentity) -> bool {
    name.split_once('/').is_some_and(|(owner, repo)| {
        OwnerName::new(owner).is_ok_and(|owner| owner == project.owner)
            && RepoName::new(repo).is_ok_and(|repo| repo == project.repo)
    })
}

/// A value that decodes, or anything else, which reads as empty.
#[derive(Deserialize)]
#[serde(untagged)]
enum Lenient<T> {
    Read(T),
    Malformed(IgnoredAny),
}

impl<T: Default> Lenient<T> {
    fn or_empty(self) -> T {
        match self {
            Self::Read(value) => value,
            Self::Malformed(_) => T::default(),
        }
    }
}

type RawKeys = BTreeMap<String, Lenient<Vec<String>>>;

impl<'de> Deserialize<'de> for HeaderSites {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw: Lenient<BTreeMap<String, Lenient<RawKeys>>> = Lenient::deserialize(deserializer)?;
        let keys = |raw: RawKeys| raw.into_iter().map(|(k, v)| (k, v.or_empty())).collect();
        Ok(Self(
            raw.or_empty()
                .into_iter()
                .map(|(project, raw)| (project, keys(raw.or_empty())))
                .collect(),
        ))
    }
}

#[cfg(test)]
#[path = "header_sites_tests.rs"]
mod tests;
