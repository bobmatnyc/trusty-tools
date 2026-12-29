//! Reads the own documents of one named account's Drive: whose Drive it is,
//! one page of files or folders, the content of one file. #14482
//!
//! Why: the Drive import must not be able to list the file of another person
//! or of a shared drive, and must know when an answer is not whole. The
//! shared calls in `bulk` and `services::drive` leave both to the caller.
//! What: [`DriveReader`] over the shared reads. Every request is a GET, the
//! query is fixed here up to the time slice, and an item that does not fit
//! the question is an error, not a row less.
//! Test: `drive_reader_tests.rs` beside this file.

use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;

use crate::api::bulk::{DRIVE_FOLDER_MIME, pct_encode};
use crate::api::client::BaseClient;
use crate::api::constants::DRIVE_API_BASE;
use crate::api::read_only::Reads;
pub use crate::api::read_only::{ReadError, Wait};

/// Items per listing page: the most Drive allows.
const PAGE: usize = 1000;
/// The most bytes of one content; Google's exports end at 10 MB as well.
pub const MAX_CONTENT: usize = 10 * 1024 * 1024;
/// How long a server error on one content is waited out.
const CONTENT_WAIT: Duration = Duration::from_secs(60);
const FIELDS: &str = "id,name,mimeType,modifiedTime,size,parents,trashed,ownedByMe,\
                      owners(emailAddress),driveId,webViewLink";
const DOCX: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const PPTX: &str = "application/vnd.openxmlformats-officedocument.presentationml.presentation";

/// The sorts of document an import reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DocKind {
    /// A Google document.
    GoogleDoc,
    /// A Google spreadsheet.
    GoogleSheet,
    /// A Google presentation.
    GoogleSlides,
    /// A PDF file.
    Pdf,
    /// Plain text.
    Text,
    /// Markdown.
    Markdown,
    /// Values separated by commas.
    Csv,
    /// A Word file.
    Docx,
    /// An Excel file.
    Xlsx,
    /// A PowerPoint file.
    Pptx,
}

impl DocKind {
    /// Every sort, in the order a report shows them.
    pub const ALL: [DocKind; 10] = [
        DocKind::GoogleDoc,
        DocKind::GoogleSheet,
        DocKind::GoogleSlides,
        DocKind::Pdf,
        DocKind::Text,
        DocKind::Markdown,
        DocKind::Csv,
        DocKind::Docx,
        DocKind::Xlsx,
        DocKind::Pptx,
    ];

    /// The MIME type Drive gives a file of this sort.
    pub fn mime(self) -> &'static str {
        match self {
            DocKind::GoogleDoc => "application/vnd.google-apps.document",
            DocKind::GoogleSheet => "application/vnd.google-apps.spreadsheet",
            DocKind::GoogleSlides => "application/vnd.google-apps.presentation",
            DocKind::Pdf => "application/pdf",
            DocKind::Text => "text/plain",
            DocKind::Markdown => "text/markdown",
            DocKind::Csv => "text/csv",
            DocKind::Docx => DOCX,
            DocKind::Xlsx => XLSX,
            DocKind::Pptx => PPTX,
        }
    }

    /// The word for this sort in an entry and in a report.
    pub fn as_str(self) -> &'static str {
        match self {
            DocKind::GoogleDoc => "google-doc",
            DocKind::GoogleSheet => "google-sheet",
            DocKind::GoogleSlides => "google-slides",
            DocKind::Pdf => "pdf",
            DocKind::Text => "text",
            DocKind::Markdown => "markdown",
            DocKind::Csv => "csv",
            DocKind::Docx => "docx",
            DocKind::Xlsx => "xlsx",
            DocKind::Pptx => "pptx",
        }
    }

    /// The form Google exports it in; `None` for a file with bytes.
    pub fn export(self) -> Option<&'static str> {
        match self {
            DocKind::GoogleDoc | DocKind::GoogleSlides => Some("text/plain"),
            // A workbook, because a CSV export holds the first sheet only.
            DocKind::GoogleSheet => Some(XLSX),
            _ => None,
        }
    }

    fn of_mime(mime: &str) -> Option<DocKind> {
        DocKind::ALL.into_iter().find(|k| k.mime() == mime)
    }
}

/// One own file, or one own folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveItem {
    /// Its Drive id.
    pub id: String,
    /// Its name as its owner wrote it.
    pub name: String,
    /// `None` for a folder.
    pub kind: Option<DocKind>,
    /// When its content or name last changed.
    pub modified: DateTime<Utc>,
    /// Its size, when Drive knows one.
    pub size: Option<u64>,
    /// The one folder it lies in; `None` when it has none or more than one.
    pub parent: Option<String>,
    /// The address that shows it in a browser.
    pub link: String,
}

/// One page of a listing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrivePage {
    /// The items of the page.
    pub items: Vec<DriveItem>,
    /// The token of the page after it.
    pub next: Option<String>,
    /// Whether Drive says that it did not search everything.
    pub incomplete: bool,
}

/// What a listing asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Listing {
    /// The files of every [`DocKind`].
    Files,
    /// The folders.
    Folders,
}

/// Reads the own Drive of one account.
///
/// Test: `the_drive_reader_only_gets_and_lists_only_own_items`.
pub struct DriveReader {
    reads: Reads,
}

impl DriveReader {
    /// A reader for exactly the profile `account`; there is no default.
    pub fn new(client: BaseClient, account: &str, wait: Wait) -> DriveReader {
        DriveReader {
            reads: Reads::new(client, account, wait),
        }
    }

    /// The address of the account whose Drive this sign-in opens, in lower
    /// case.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` when the answer names no address.
    pub async fn address(&self) -> Result<String, ReadError> {
        let url = format!("{DRIVE_API_BASE}/about?fields=user(emailAddress)");
        let about = self.reads.json(&url).await?;
        about["user"]["emailAddress"]
            .as_str()
            .map(|a| a.trim().to_lowercase())
            .filter(|a| !a.is_empty())
            .ok_or(ReadError::BadReply)
    }

    /// The id of the top folder of the own Drive.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` when the answer holds no id.
    pub async fn top(&self) -> Result<String, ReadError> {
        let url = format!("{DRIVE_API_BASE}/files/root?fields=id");
        let top = self.reads.json(&url).await?;
        let id = top["id"].as_str().filter(|id| is_drive_id(id));
        id.map(String::from).ok_or(ReadError::BadReply)
    }

    /// One page of the items `me` owns, not in the bin, that last changed
    /// from `after` to before `before`; both count in whole seconds.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` for an answer that is not surely a page, or
    /// that holds an item of another owner, of a shared drive, in the bin, of
    /// another sort or outside the time asked for.
    /// Test: `an_item_that_was_not_asked_for_is_refused`.
    pub async fn list(
        &self,
        me: &str,
        what: Listing,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<DrivePage, ReadError> {
        let sorts: Vec<String> = match what {
            Listing::Folders => vec![DRIVE_FOLDER_MIME.to_string()],
            Listing::Files => DocKind::ALL.iter().map(|k| k.mime().to_string()).collect(),
        };
        let sorts: Vec<String> = sorts.iter().map(|m| format!("mimeType = '{m}'")).collect();
        let at = |t: DateTime<Utc>| t.to_rfc3339_opts(SecondsFormat::Secs, true);
        let query = format!(
            "'me' in owners and trashed = false and ({}) and modifiedTime >= '{}' and \
             modifiedTime < '{}'",
            sorts.join(" or "),
            at(after),
            at(before)
        );
        let mut url = format!(
            "{DRIVE_API_BASE}/files?q={}&fields={}&pageSize={PAGE}&corpora=user&spaces=drive",
            pct_encode(&query),
            pct_encode(&format!("nextPageToken,incompleteSearch,files({FIELDS})"))
        );
        if let Some(token) = page {
            url.push_str(&format!("&pageToken={}", pct_encode(token)));
        }
        let reply = self.reads.json(&url).await?;
        let raw: RawPage = serde_json::from_value(reply).map_err(|_| ReadError::BadReply)?;
        let items = raw.files.into_iter().map(|f| {
            let item = item_of(f, me)?;
            let sort = item.kind.is_some() == (what == Listing::Files);
            // The question counts in seconds, so the answer is held to them.
            let when = item.modified.timestamp();
            let asked = (after.timestamp()..before.timestamp()).contains(&when);
            (sort && asked).then_some(item)
        });
        Ok(DrivePage {
            items: items.collect::<Option<_>>().ok_or(ReadError::BadReply)?,
            next: raw.next.filter(|n| !n.is_empty()),
            incomplete: raw.incomplete,
        })
    }

    /// What the file `id` is now: its folder, name and time; `None` when it is
    /// no longer an own file of `me` outside the bin and every shared drive.
    ///
    /// # Errors
    /// [`ReadError`]; `BadReply` for an odd id or an answer about another file.
    /// Test: `a_file_that_changed_hands_is_no_own_item`.
    pub async fn item(&self, me: &str, id: &str) -> Result<Option<DriveItem>, ReadError> {
        if !is_drive_id(id) {
            return Err(ReadError::BadReply);
        }
        let fields = pct_encode(FIELDS);
        let url = format!("{DRIVE_API_BASE}/files/{id}?fields={fields}");
        let reply = self.reads.json(&url).await?;
        let raw: RawFile = serde_json::from_value(reply).map_err(|_| ReadError::BadReply)?;
        match raw.id == id {
            true => Ok(item_of(raw, me)),
            false => Err(ReadError::BadReply),
        }
    }

    /// The content of one file: an export for a Google document, else its
    /// bytes; at most [`MAX_CONTENT`].
    ///
    /// # Errors
    /// [`ReadError`]; `TooLarge` over the limit, `BadReply` for an odd id.
    pub async fn content(&self, id: &str, kind: DocKind) -> Result<Vec<u8>, ReadError> {
        if !is_drive_id(id) {
            return Err(ReadError::BadReply);
        }
        let url = match kind.export() {
            Some(mime) => format!(
                "{DRIVE_API_BASE}/files/{id}/export?mimeType={}",
                pct_encode(mime)
            ),
            None => format!("{DRIVE_API_BASE}/files/{id}?alt=media"),
        };
        self.reads.bytes(&url, MAX_CONTENT, CONTENT_WAIT).await
    }
}

/// Whether `id` has the form of a Drive id; it becomes part of a URL.
///
/// Test: `an_item_that_was_not_asked_for_is_refused`.
pub fn is_drive_id(id: &str) -> bool {
    (10..=200).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

#[derive(Deserialize)]
struct RawPage {
    /// Required, so an answer without a list is never an empty page.
    files: Vec<RawFile>,
    #[serde(default, rename = "nextPageToken")]
    next: Option<String>,
    /// Required: without it nobody knows whether the page is whole.
    #[serde(rename = "incompleteSearch")]
    incomplete: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    id: String,
    name: String,
    mime_type: String,
    modified_time: DateTime<Utc>,
    size: Option<String>,
    #[serde(default)]
    parents: Vec<String>,
    trashed: bool,
    // A file of a shared drive has neither, and is then no own one.
    #[serde(default)]
    owned_by_me: bool,
    #[serde(default)]
    owners: Vec<RawOwner>,
    drive_id: Option<String>,
    web_view_link: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOwner {
    email_address: String,
}

/// The item of one row; `None` when it is not surely an own one.
fn item_of(f: RawFile, me: &str) -> Option<DriveItem> {
    let mine = f.owned_by_me
        && !f.owners.is_empty()
        && f.owners
            .iter()
            .all(|o| o.email_address.trim().eq_ignore_ascii_case(me));
    if !mine || f.trashed || f.drive_id.is_some() || !is_drive_id(&f.id) {
        return None;
    }
    let kind = DocKind::of_mime(&f.mime_type);
    if kind.is_none() && f.mime_type != DRIVE_FOLDER_MIME {
        return None;
    }
    let link = f.web_view_link.filter(|l| l.starts_with("https://"));
    let mut parents = f.parents.into_iter();
    Some(DriveItem {
        kind,
        modified: f.modified_time,
        size: f.size.and_then(|s| s.parse().ok()),
        parent: parents.next().filter(|_| parents.next().is_none()),
        link: link.unwrap_or_else(|| format!("https://drive.google.com/open?id={}", f.id)),
        id: f.id,
        name: f.name,
    })
}

#[cfg(test)]
#[path = "drive_reader_tests.rs"]
mod tests;
