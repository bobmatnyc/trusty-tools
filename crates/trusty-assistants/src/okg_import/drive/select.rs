//! Which files of a Drive the import takes. #14482
//!
//! Why: the owner accepted the counts of a metadata run; the import must take
//! exactly the files of its rule, and say so when a listing is not whole.
//! What: [`select`] lists the own files that changed since [`window`] in
//! slices of two weeks, page by page, and every own folder. A slice that
//! Drive calls incomplete is cut in halves, down to one second. A file stays
//! out when a listed folder covers it, or when its chain of folders cannot be
//! followed to the top.
//! Test: `the_selection_follows_the_rule_of_the_metadata_run`,
//! `an_incomplete_slice_is_cut_and_then_counted`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, TimeZone, Utc};
use trusty_gworkspace::api::drive_reader::{DriveItem, Listing};

use super::leave_out::{LeaveOut, path_of};
use super::{DriveError, DriveSource};

/// The reason of a file whose folders do not lead to the top.
pub(super) const UNSEEN: &str = "unseen-folder";
/// The length of one slice, in days.
const SLICE: i64 = 14;
/// How often one listing may cut a slice in halves; after that an incomplete
/// slice is only counted, so a Drive that never answers whole ends the run.
const CUTS: usize = 500;

/// One own file of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Found {
    pub item: DriveItem,
    /// The path of its folder; empty at the top.
    pub folder: String,
    /// Why the owner's list or an unseen folder keeps it out.
    pub out: Option<String>,
}

/// The own folders as one listing gave them.
#[derive(Debug, Default)]
pub(super) struct Places {
    folders: HashMap<String, DriveItem>,
    top: String,
}

impl Places {
    /// Every own folder, read again; `before` must be later than now, since a
    /// rename during the run gives a folder a new time.
    ///
    /// What: a folder that an incomplete answer does not name is unseen, and
    /// the files in it are left out and counted.
    /// Test: `a_folder_renamed_during_the_run_stops_it`.
    pub(super) async fn again(
        &self,
        source: &dyn DriveSource,
        me: &str,
        before: DateTime<Utc>,
    ) -> Result<Places, DriveError> {
        let span = vec![(DateTime::UNIX_EPOCH, before)];
        let (folders, _) = listing(source, me, Listing::Folders, span).await?;
        let top = self.top.clone();
        Ok(Places { folders, top })
    }

    /// The folder path of `item`, and whether it leads to the top.
    pub(super) fn of(&self, item: &DriveItem) -> (String, bool) {
        place(item, &self.folders, &self.top)
    }

    /// The whole path of the folder `id`, and whether it leads to the top;
    /// `None` for a folder nobody has seen.
    pub(super) fn path(&self, id: &str) -> Option<(String, bool)> {
        if id == self.top {
            return Some((String::new(), true));
        }
        let folder = self.folders.get(id)?;
        let (above, sure) = self.of(folder);
        let own = path_of([folder.name.as_str()].into_iter());
        let path = match above.as_str() {
            "" => own,
            above => format!("{above} / {own}"),
        };
        Some((path, sure))
    }

    /// Mark the lines of `list` that a folder which leads to the top matches.
    pub(super) fn mark(&self, list: &mut LeaveOut) {
        list.unmark();
        for id in self.folders.keys() {
            if let Some((path, sure)) = self.path(id) {
                // Only the mark on the list counts here.
                let _ = list.judge(&path, sure);
            }
        }
    }
}

/// Every own file of the window, sorted by time.
#[derive(Debug, Default)]
pub(super) struct Selection {
    pub files: Vec<Found>,
    /// How many slices cannot be shown to be whole.
    pub incomplete: usize,
    /// The numbers of the list's lines that match no folder.
    pub unmatched: Vec<usize>,
    /// The folders the files were judged by.
    pub places: Places,
}

/// The start of the window: one year back, at the start of the day, and never
/// after the 28th, as the accepted metadata run counts.
///
/// Test: `the_window_is_the_one_of_the_metadata_run`.
pub(super) fn window(now: DateTime<Utc>) -> DateTime<Utc> {
    let (year, month, day) = (now.year() - 1, now.month(), now.day().min(28));
    let start = Utc.with_ymd_and_hms(year, month, day, 0, 0, 0).single();
    start.unwrap_or(now)
}

/// List and judge; see the module doc. `me` is the owner's address.
///
/// # Errors
/// A failed listing: half a list is no selection.
pub(super) async fn select(
    source: &dyn DriveSource,
    me: &str,
    list: &mut LeaveOut,
    now: DateTime<Utc>,
) -> Result<Selection, DriveError> {
    let top = source.top().await?;
    let start = window(now);
    let mut spans = Vec::new();
    let mut at = start;
    while at < now {
        let next = (at + Duration::days(SLICE)).min(now);
        spans.push((at, next));
        at = next;
    }
    let (files, open_files) = listing(source, me, Listing::Files, spans.clone()).await?;
    // A folder keeps its old date, so all of them count.
    spans.push((DateTime::UNIX_EPOCH, start));
    let (folders, open_folders) = listing(source, me, Listing::Folders, spans).await?;

    // A listed folder without a file in the window is still a known one.
    let places = Places { folders, top };
    places.mark(list);
    let mut found = Vec::new();
    for item in files.into_values() {
        let (folder, sure) = places.of(&item);
        let out = list.judge(&folder, sure);
        let out = out.or_else(|| (!sure).then(|| UNSEEN.to_string()));
        found.push(Found { item, folder, out });
    }
    found.sort_by(|a, b| (a.item.modified, &a.item.id).cmp(&(b.item.modified, &b.item.id)));
    Ok(Selection {
        files: found,
        incomplete: open_files + open_folders,
        unmatched: list.unmatched(),
        places,
    })
}

/// The folder path of `item`, and whether it leads to the top.
fn place(item: &DriveItem, folders: &HashMap<String, DriveItem>, top: &str) -> (String, bool) {
    let (mut names, mut seen) = (Vec::new(), HashSet::new());
    let mut at = item.parent.as_deref();
    while let Some(folder) = at.and_then(|id| folders.get(id)) {
        if !seen.insert(folder.id.as_str()) {
            break;
        }
        names.push(folder.name.as_str());
        at = folder.parent.as_deref();
    }
    (path_of(names.into_iter().rev()), at == Some(top))
}

/// Every item of `spans` by its id, and how many spans stayed incomplete.
async fn listing(
    source: &dyn DriveSource,
    me: &str,
    what: Listing,
    mut spans: Vec<(DateTime<Utc>, DateTime<Utc>)>,
) -> Result<(HashMap<String, DriveItem>, usize), DriveError> {
    let mut items = HashMap::new();
    let (mut incomplete, mut cuts) = (0, 0);
    while let Some((after, before)) = spans.pop() {
        let (mut whole, mut pages) = (true, HashSet::new());
        let mut page: Option<String> = None;
        loop {
            let got = source
                .list(me, what, after, before, page.as_deref())
                .await?;
            whole &= !got.incomplete;
            items.extend(got.items.into_iter().map(|i| (i.id.clone(), i)));
            page = got.next;
            match &page {
                None => break,
                Some(token) if !pages.insert(token.clone()) => return Err(DriveError::SamePage),
                Some(_) => {}
            }
        }
        if whole {
            continue;
        }
        let seconds = (before - after).num_seconds();
        if seconds > 1 && cuts < CUTS {
            cuts += 1;
            let middle = after + Duration::seconds(seconds / 2);
            spans.extend([(after, middle), (middle, before)]);
        } else {
            incomplete += 1;
        }
    }
    Ok((items, incomplete))
}
