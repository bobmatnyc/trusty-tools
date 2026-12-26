//! Pages of an ordered result (#14392).
//!
//! Why: the tree has no index and no server state, so a cursor must hold all
//! it needs, and a page after a change must not repeat or lose items.
//! What: a cursor is `<offset>.<check>`; the check is a hash of the request
//! and of the last item shown. When that item is no longer at its place, or
//! the cursor comes from another request, it is refused, never guessed.
//! Test: `super::tests::pages_cover_every_item_once_in_one_order`,
//! `super::tests::a_foreign_or_stale_cursor_is_refused`.

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::size::{MAX_ITEMS, printed_len};
use super::{Answer, CONTRACT_VERSION, Okg, OkgReadError};

/// Page size limits and defaults.
pub(super) const MAX_LIMIT: usize = 200;
pub(super) const DEFAULT_LIMIT: usize = 50;
/// A typeahead shows few results.
pub(super) const SUGGEST_LIMIT: usize = 10;

/// Which part of a result to return.
#[derive(Debug, Clone, Default)]
pub(crate) struct Page {
    pub limit: usize,
    pub cursor: Option<String>,
}

/// The check part of a cursor after the item with key `key`.
pub(super) fn check(scope: &[&str], key: &str) -> String {
    let mut hash = Sha256::new();
    for part in scope.iter().copied().chain([key]) {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())[..16].to_string()
}

/// The page of the ordered `items` that `page` asks for.
///
/// What: `args` are the request's own arguments and `key` names an item
/// uniquely; both enter the cursor's check. `show` builds only the items of
/// this page. The limit is held within 1 and [`MAX_LIMIT`]. A page ends early,
/// with a cursor, before its items print over [`MAX_ITEMS`] bytes.
/// Test: `super::tests::pages_cover_every_item_once_in_one_order`,
/// `super::tests::no_reply_is_over_the_limit`.
pub(super) fn answer<I, T: Serialize>(
    okg: &Okg,
    command: &'static str,
    args: &str,
    page: &Page,
    items: &[I],
    key: impl Fn(&I) -> String,
    show: impl Fn(&I) -> T,
) -> Result<Answer<T>, OkgReadError> {
    let limit = page.limit.clamp(1, MAX_LIMIT);
    let scope = [okg.instance.as_str(), command, args];
    let start = match &page.cursor {
        None => 0,
        Some(cursor) => cursor
            .split_once('.')
            .and_then(|(n, sum)| Some((n.parse::<usize>().ok()?, sum)))
            .filter(|(n, sum)| {
                n.checked_sub(1)
                    .and_then(|last| items.get(last))
                    .is_some_and(|last| check(&scope, &key(last)) == *sum)
            })
            .map(|(n, _)| n)
            .ok_or(OkgReadError::StaleCursor)?,
    };
    let last = start.saturating_add(limit).min(items.len());
    let (mut shown, mut bytes) = (Vec::new(), 0);
    for item in &items[start..last] {
        let one = show(item);
        bytes += printed_len(&one) + 1;
        if bytes > MAX_ITEMS && !shown.is_empty() {
            break;
        }
        shown.push(one);
    }
    let end = start + shown.len();
    let next_cursor = (end < items.len())
        .then(|| items.get(end - 1))
        .flatten()
        .map(|last| format!("{end}.{}", check(&scope, &key(last))));
    Ok(Answer {
        version: CONTRACT_VERSION,
        command,
        instance: okg.instance.clone(),
        entry: None,
        total: items.len(),
        limit,
        next_cursor,
        skipped: okg.skipped.clone(),
        items: shown,
    })
}
