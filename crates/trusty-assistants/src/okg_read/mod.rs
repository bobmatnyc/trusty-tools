//! `ta okg types|list|suggest|search|neighbours|show`: read one assistant's
//! knowledge tree (#14392).
//!
//! Why: nothing outside a model turn could browse an assistant's OKG. The
//! owner needs it at the terminal, and the iPad page (#14391) needs the same
//! answers as JSON.
//! What: [`Okg::open`] reads `<home>/okg` of ONE named instance through
//! [`trusty_okf::bundle::tree::read_tree`]: no write, no lock, no index, no
//! daemon, no model call. A home or tree that is a link is refused, so no
//! other assistant's tree is reachable. The queries live in [`query`], the
//! links in [`links`], one whole entry in [`show`], paging in [`page`], the
//! size limits in [`size`], the command line in [`cli`].
//! Every answer is an [`Answer`], the versioned JSON contract, and carries
//! the count of files it left out.
//! Test: `super::okg_read::tests`, `tests/okg_read_cli.rs`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_yaml::Value;
use trusty_okf::OkfError;
use trusty_okf::bundle::graph::{edges, summarise};
use trusty_okf::bundle::tree::{SkipReason, TreeEntry, read_tree};
use trusty_okf::format::search_fold::fold_search;

use crate::assistants::home::OKG_DIR;
use crate::assistants::{AssistantHome, AssistantInstanceId};
use size::{MAX_FIELD, MAX_LISTED, clip};

pub(crate) mod cli;
mod links;
mod page;
mod query;
mod show;
mod size;
#[cfg(test)]
mod tests;

/// The version of the JSON contract. A field may be added without a new
/// version; a changed or removed one needs it.
pub(crate) const CONTRACT_VERSION: u32 = 1;

/// The exit status of a refused request, as `ta plan` and `ta contacts` use.
pub(crate) const EXIT_REFUSED: u8 = 2;

/// The type shown for an entry whose file names none.
const UNTYPED: &str = "untyped";

/// What sort of refusal or failure an [`OkgReadError`] is; `error.kind` in
/// the JSON.
///
/// Why: a caller must act on it without reading the message.
/// Test: `tests::every_refusal_has_its_kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RefusalKind {
    /// No such assistant or entry.
    NotFound,
    /// The text is no id, and more than one entry has it as its name.
    Ambiguous,
    /// The cursor is not of this request, or the tree changed since.
    Changed,
    /// An argument that can never be right.
    InvalidInput,
    /// It is there and cannot be read.
    Unreadable,
}

/// Why an OKG read failed. No message names another assistant or its tree.
#[derive(Debug, thiserror::Error)]
pub(crate) enum OkgReadError {
    #[error("not an assistant instance name: {0:?}")]
    InvalidInstance(String),
    #[error("no assistant instance {0:?}; `ta list` shows the instances")]
    UnknownInstance(String),
    #[error("the home or okg folder of {0:?} is a link or not a folder; it is not read")]
    NotOwnTree(String),
    #[error("not an entry id: {0:?}; an id is a path inside the tree, as `list` prints it")]
    InvalidId(String),
    #[error("no entry {0:?} in this assistant's OKG")]
    UnknownEntry(String),
    #[error("no entry has the id {0:?}, and {1} entries have that name; use an id `list` prints")]
    AmbiguousName(String, usize),
    #[error("the file of entry {0:?} is damaged, too large or unreadable")]
    UnreadableEntry(String),
    #[error("the answer is over 1 MiB; ask for a smaller page")]
    TooLarge,
    #[error("the query holds no letter or digit")]
    EmptyQuery,
    #[error("the cursor does not fit this request or the tree changed; start again without it")]
    StaleCursor,
    #[error("this assistant's OKG cannot be read: {0}")]
    Read(#[from] OkfError),
}

impl OkgReadError {
    /// Whether the request was refused, as opposed to a failed read.
    pub(crate) fn is_refusal(&self) -> bool {
        !matches!(self, OkgReadError::Read(_) | OkgReadError::TooLarge)
    }

    /// Test: `tests::every_refusal_has_its_kind`.
    pub(crate) fn kind(&self) -> RefusalKind {
        match self {
            Self::UnknownInstance(_) | Self::UnknownEntry(_) => RefusalKind::NotFound,
            Self::AmbiguousName(..) => RefusalKind::Ambiguous,
            Self::StaleCursor => RefusalKind::Changed,
            Self::InvalidInstance(_) | Self::InvalidId(_) | Self::EmptyQuery => {
                RefusalKind::InvalidInput
            }
            Self::NotOwnTree(_) | Self::UnreadableEntry(_) | Self::TooLarge | Self::Read(_) => {
                RefusalKind::Unreadable
            }
        }
    }
}

/// Where an entry came from. Absent parts are left out of the JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Source {
    /// The registered source that wrote the entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The item's id within that source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trust: Option<String>,
    /// One reference of the entry's own `sources` list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
}

/// One entry, as every answer shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Entry {
    /// The tree-relative path without `.md`: stable while the file stays.
    pub id: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: String,
    /// The first [`MAX_LISTED`] sources.
    pub sources: Vec<Source>,
    /// How many sources the entry has in all.
    pub sources_total: usize,
}

/// What one answer left out: files that could not be shown, per reason.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(crate) struct Skipped {
    pub total: usize,
    pub reasons: BTreeMap<SkipReason, usize>,
}

/// One page of one command's result: the JSON contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Answer<T> {
    pub version: u32,
    pub command: &'static str,
    pub instance: String,
    /// The entry a `neighbours` answer is about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<Entry>,
    /// Items over all pages.
    pub total: usize,
    pub limit: usize,
    /// Pass back as `--cursor` for the next page; `null` on the last one.
    pub next_cursor: Option<String>,
    pub skipped: Skipped,
    pub items: Vec<T>,
}

/// One entry with the parts the queries need.
#[derive(Debug)]
struct Node {
    entry: Entry,
    /// The title under the search fold.
    folded: String,
    aliases: Vec<String>,
    description: String,
    body: String,
    /// The front matter as the file has it.
    front: Value,
    /// `(label, link target)`, sorted, without repeats.
    edges: Vec<(String, String)>,
}

/// One assistant's tree, read into memory for one command.
#[derive(Debug)]
pub(crate) struct Okg {
    instance: String,
    /// Sorted by id.
    nodes: Vec<Node>,
    /// Ids of files that are there and could not be read.
    unread: BTreeSet<String>,
    skipped: Skipped,
}

impl Okg {
    /// Read the tree of `instance` under the assistants root `root`.
    ///
    /// Why: isolation. The instance name is the only input that picks a
    /// path, and it is one validated folder name.
    /// What: refuses an invalid or unknown name, and a home or okg folder
    /// that is a link. A home without an okg folder is an empty tree.
    /// Test: `tests::an_unknown_or_unsafe_instance_is_refused`,
    /// `tests::a_home_or_tree_that_is_a_link_is_refused`.
    pub(crate) fn open(root: &Path, instance: &str) -> Result<Self, OkgReadError> {
        let id = AssistantInstanceId::new(instance)
            .map_err(|_| OkgReadError::InvalidInstance(instance.to_string()))?;
        let home = AssistantHome::under(root, id);
        let name = home.id().to_string();
        // The home is opened once and never looked up again by its path.
        let tree = read_tree(home.path(), OKG_DIR).map_err(|e| match e {
            OkfError::PathEscape(_) => OkgReadError::NotOwnTree(name.clone()),
            OkfError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound => {
                OkgReadError::UnknownInstance(name.clone())
            }
            other => OkgReadError::Read(other),
        })?;
        Ok(Self {
            instance: name,
            nodes: tree.entries.into_iter().map(Node::from).collect(),
            unread: tree.unread,
            skipped: Skipped {
                total: tree.skipped.values().sum(),
                reasons: tree.skipped,
            },
        })
    }
}

impl From<TreeEntry> for Node {
    fn from(read: TreeEntry) -> Self {
        let TreeEntry { id, entity } = read;
        let text = |key: &str| {
            entity
                .get_str(key)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        let title = text("title").unwrap_or_else(|| slug(id.as_str()).to_string());
        let mut found = edges(&entity);
        found.sort();
        found.dedup();
        let description = text("description")
            .and_then(|_| summarise(&entity))
            .unwrap_or_default();
        let mut aliases = strings(entity.frontmatter.get("aliases"));
        let shown = clip(&title, MAX_FIELD);
        if shown != title {
            // A link still finds the entry by its whole title.
            aliases.push(title.clone());
        }
        let kind = text("type").unwrap_or_else(|| UNTYPED.to_string());
        let (sources, sources_total) = sources(&entity.frontmatter);
        Node {
            folded: fold_search(&title),
            entry: Entry {
                id: id.as_str().to_string(),
                title: shown,
                kind: clip(&kind, MAX_FIELD),
                sources,
                sources_total,
            },
            aliases,
            description,
            edges: found,
            body: entity.body,
            front: entity.frontmatter,
        }
    }
}

/// The last segment of an id.
fn slug(id: &str) -> &str {
    id.rsplit('/').next().unwrap_or(id)
}

/// The non-empty strings of a scalar or list value.
fn strings(value: Option<&Value>) -> Vec<String> {
    let of = |v: &Value| v.as_str().map(str::to_string).filter(|s| !s.is_empty());
    match value {
        Some(Value::Sequence(list)) => list.iter().filter_map(of).collect(),
        Some(one) => of(one).into_iter().collect(),
        None => Vec::new(),
    }
}

/// The provenance keys an ingest writes, then the entry's own `sources`
/// list, whose items are a plain string or a mapping with `resource`: the
/// first [`MAX_LISTED`] of them and how many there are.
/// Test: `tests::an_entry_names_its_sources`,
/// `tests::sources_and_candidates_are_capped_with_their_total`.
fn sources(front: &Value) -> (Vec<Source>, usize) {
    let cut = |s: &str| clip(s, MAX_FIELD);
    let text = |key: &str| front.get(key).and_then(Value::as_str).map(cut);
    let ingest = Source {
        source_id: text("source_id"),
        kind: text("source_kind"),
        item_id: text("source_item_id"),
        timestamp: text("source_timestamp"),
        trust: text("trust"),
        resource: None,
    };
    let mut out = Vec::new();
    if ingest.source_id.is_some() || ingest.item_id.is_some() {
        out.push(ingest);
    }
    let listed = match front.get("sources") {
        Some(Value::Sequence(list)) => list.as_slice(),
        Some(one) => std::slice::from_ref(one),
        None => &[],
    };
    let named: Vec<&str> = listed
        .iter()
        .filter_map(|item| item.as_str().or_else(|| item.get("resource")?.as_str()))
        .collect();
    let total = out.len() + named.len();
    let room = MAX_LISTED - out.len();
    out.extend(named.into_iter().take(room).map(|resource| Source {
        resource: Some(cut(resource)),
        ..Source::default()
    }));
    (out, total)
}
