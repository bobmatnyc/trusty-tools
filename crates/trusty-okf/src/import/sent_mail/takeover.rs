//! Takes over the entries an earlier import wrote, without a change to them.
//! #14391
//!
//! Why: the earlier imports kept no journal and no ledger, and they wrote the
//! time, the source and the text in their own form. To write such an entry
//! again would only replace its text by another reading of the same mail.
//! What: [`SentMailImport::adopt`] puts the listed files that still have a
//! listed hash into the revision journal, and [`SentMailImport::settle`] puts
//! their mails and people into the ledger, so no run asks for them again.
//! Both write the import's own records only.
//! Test: `a_takeover_changes_no_entry_and_adds_none`,
//! `a_run_stopped_at_any_step_goes_on_to_the_same_tree`.

use std::collections::{BTreeMap, BTreeSet};

use super::entry::{mail_of, person_item};
use super::{PERSON, SentMailImport};
use crate::OkfError;
use crate::bundle::ops::failpoint;
use crate::bundle::paths::append_line;
use crate::bundle::record::instant_string;
use crate::format::concept::parse_concept;
use crate::format::hash::{bytes_hash, content_hash};
use crate::format::id::ConceptId;
use crate::state::revisions::{ORIGIN_SOURCE, REVISIONS_REL, RevisionLine, run_id};

/// Concept ID to the SHA-256 (hex) of each content an earlier import gave it.
pub type Takeover = BTreeMap<String, BTreeSet<String>>;

/// The `op_kind` of a journal line that takes a file over.
pub(super) const ADOPT: &str = "adopt";

impl SentMailImport {
    /// Record the files whose bytes `takeover` names as an import's own.
    ///
    /// Why: the record goes in before any other write, so a stopped run needs
    /// no second proof.
    pub(super) fn adopt(&mut self, takeover: &Takeover) -> Result<(), OkfError> {
        let stamp = instant_string(&self.now);
        let run = run_id(ADOPT, &[&stamp, &self.store.id]);
        let mut lines = Vec::new();
        for (id, listed) in takeover {
            if !(id.starts_with("mail/") || id.starts_with("people/")) {
                continue;
            }
            let Ok(cid) = ConceptId::parse(id) else {
                continue;
            };
            self.claimed.insert(id.clone());
            let Some(bytes) = self.bytes(&cid)? else {
                continue;
            };
            let disk = bytes_hash(&bytes);
            let known = listed.iter().any(|sha| disk == format!("sha256:{sha}"));
            if !known || self.standing(id, &disk).is_ok() {
                continue;
            }
            let (c, _) = parse_concept(cid, &String::from_utf8_lossy(&bytes))?;
            let line = RevisionLine {
                id: id.clone(),
                content: content_hash(&c).as_str().to_string(),
                bytes: disk.clone(),
                op_kind: ADOPT.to_string(),
                now: stamp.clone(),
                run: run.clone(),
                op: None,
                step: None,
                proven: Some(true),
                origin: Some(ORIGIN_SOURCE.to_string()),
            };
            lines.push(line.json()?);
            self.own(id, disk.clone());
            self.adopted.entry(id.clone()).or_default().insert(disk);
        }
        if self.out.is_some() && !lines.is_empty() {
            append_line(&self.root, REVISIONS_REL, &lines.join("\n"))?;
            failpoint("sent-mail-adopted")?;
        }
        Ok(())
    }

    /// Put the mails and people of the files taken over into the ledger.
    ///
    /// What: works from the journal and not from the list, so a run without
    /// the list goes on where a stopped one with it ended. A file that has
    /// other bytes by now is not recorded. A dry run only remembers the items.
    pub(super) fn settle(&mut self) -> Result<(), OkfError> {
        let mut items: Vec<(String, String, String)> = Vec::new();
        for id in self.adopted.keys() {
            if let Some(mail) = mail_of(id) {
                items.push((mail.to_string(), mail.to_string(), id.clone()));
            }
        }
        for (address, id) in &self.people {
            if self.adopted.contains_key(id) {
                items.push((person_item(address), PERSON.to_string(), id.clone()));
            }
        }
        items.sort();
        for (item, fingerprint, id) in items {
            if self.ledger.contains(&item) {
                continue;
            }
            let Some(bytes) = self.bytes(&ConceptId::parse(&id)?)? else {
                continue;
            };
            let ours = self.adopted.get(&id);
            if !ours.is_some_and(|all| all.contains(&bytes_hash(&bytes))) {
                continue;
            }
            if self.out.is_some() {
                let record = self.record(item, &fingerprint, id, None);
                self.ledger.append(record)?;
                failpoint("sent-mail-ledger")?;
            } else {
                self.settled.insert(item);
            }
        }
        Ok(())
    }
}
