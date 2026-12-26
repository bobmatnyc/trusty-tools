//! Which entry a link names, and the relations of one entry (#14392).
//!
//! Why: a link holds a title, not an id, and two entries can share a title.
//! What: [`Names`] maps every name of the entries of ONE tree to their ids.
//! A link target fits an entry by its id, title, alias or file name, compared
//! without case but with accents. One fit is resolved, several are ambiguous
//! and none is unresolved; the ambiguous case lists the fits and picks none.
//! Test: `super::tests::a_link_with_two_fits_is_ambiguous`,
//! `super::tests::a_link_to_the_other_tree_stays_unresolved`.

use std::collections::{BTreeSet, HashMap};

use serde::Serialize;
use trusty_okf::bundle::paths::fold_key;
use trusty_okf::format::ConceptId;

use super::page::{Page, answer};
use super::{Answer, Entry, Node, Okg, OkgReadError, slug};

/// Seen from the entry asked about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Direction {
    /// This entry's file holds the link.
    Out,
    /// The other entry's file holds the link.
    In,
}

/// What a link's target text fits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum LinkState {
    Resolved,
    Ambiguous,
    Unresolved,
}

/// One relation of the entry asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Neighbour {
    /// The frontmatter key that holds the link.
    pub label: String,
    pub direction: Direction,
    pub state: LinkState,
    /// The link target as written.
    pub link: String,
    /// The entry at the other end; `null` for an outgoing link that is
    /// ambiguous or unresolved.
    pub entry: Option<Entry>,
    /// Every entry an ambiguous link fits; else empty.
    pub candidates: Vec<Entry>,
}

/// Every name in one tree, to the positions of its entries.
struct Names<'a> {
    nodes: &'a [Node],
    names: HashMap<String, BTreeSet<usize>>,
}

impl<'a> Names<'a> {
    fn of(nodes: &'a [Node]) -> Self {
        let mut names: HashMap<String, BTreeSet<usize>> = HashMap::new();
        for (at, node) in nodes.iter().enumerate() {
            let own = [node.entry.title.as_str(), slug(&node.entry.id)];
            for name in own
                .into_iter()
                .chain(node.aliases.iter().map(String::as_str))
            {
                names.entry(fold_key(name.trim())).or_default().insert(at);
            }
        }
        Self { nodes, names }
    }

    /// The positions `target` fits. An exact id with a folder names one entry.
    fn fits(&self, target: &str) -> Vec<usize> {
        let id = target.strip_suffix(".md").unwrap_or(target);
        if id.contains('/')
            && let Some(at) = position(self.nodes, id)
        {
            return vec![at];
        }
        let name = fold_key(target.trim());
        // A link `[[Ann Example]]` fits an untitled `ann-example.md`.
        let mut fits = self.names.get(&name).cloned().unwrap_or_default();
        fits.extend(
            self.names
                .get(&name.replace(' ', "-"))
                .into_iter()
                .flatten(),
        );
        fits.into_iter().collect()
    }
}

/// The position of the entry with this id; `nodes` is id-sorted.
fn position(nodes: &[Node], id: &str) -> Option<usize> {
    nodes.binary_search_by(|n| n.entry.id.as_str().cmp(id)).ok()
}

impl Okg {
    /// The relations of the entry `id`, outgoing first, then by label, link
    /// text and the other entry's id.
    ///
    /// Test: `super::tests::neighbours_run_both_ways_with_labels`,
    /// `super::tests::an_id_outside_the_tree_is_refused`.
    pub(crate) fn neighbours(
        &self,
        id: &str,
        page: &Page,
    ) -> Result<Answer<Neighbour>, OkgReadError> {
        ConceptId::parse(id).map_err(|_| OkgReadError::InvalidId(id.to_string()))?;
        let focus =
            position(&self.nodes, id).ok_or_else(|| OkgReadError::UnknownEntry(id.to_string()))?;
        let names = Names::of(&self.nodes);
        // (direction, label, link, holder, fits)
        let mut found: Vec<(Direction, &str, &str, usize, Vec<usize>)> = Vec::new();
        for (at, node) in self.nodes.iter().enumerate() {
            for (label, link) in &node.edges {
                let fits = names.fits(link);
                if fits.contains(&focus) {
                    found.push((Direction::In, label, link, at, fits.clone()));
                }
                if at == focus {
                    found.push((Direction::Out, label, link, at, fits));
                }
            }
        }
        // `nodes` is id-sorted, so the holder's position orders by id.
        found.sort();
        let entry = |at: usize| self.nodes[at].entry.clone();
        let mut out = answer(
            self,
            "neighbours",
            id,
            page,
            &found,
            |(dir, label, link, at, _)| format!("{dir:?}\0{label}\0{link}\0{}", entry(*at).id),
            |(direction, label, link, at, fits)| {
                let state = match fits.len() {
                    0 => LinkState::Unresolved,
                    1 => LinkState::Resolved,
                    _ => LinkState::Ambiguous,
                };
                Neighbour {
                    label: label.to_string(),
                    direction: *direction,
                    state,
                    link: link.to_string(),
                    entry: match (direction, state) {
                        (Direction::In, _) => Some(entry(*at)),
                        (Direction::Out, LinkState::Resolved) => fits.first().map(|f| entry(*f)),
                        _ => None,
                    },
                    candidates: match state {
                        LinkState::Ambiguous => fits.iter().map(|f| entry(*f)).collect(),
                        _ => Vec::new(),
                    },
                }
            },
        )?;
        out.entry = Some(entry(focus));
        Ok(out)
    }
}
