//! Tests of `ta okg import-drive` against a fake Drive. No call leaves the
//! process; every name and address is invented. #14482

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::TimeZone;
use tempfile::TempDir;

use super::read::MOST_FAILURES;
use super::*;
use crate::okg_import::sha256;
use trusty_gworkspace::api::drive_reader::MAX_CONTENT;

mod accepted_tests;
mod list_tests;
mod recheck_tests;
mod removal_tests;
mod run_tests;
mod select_tests;
mod worker_tests;

const ME: &str = "ada@example.com";
const TOP: &str = "top-folder-1";
const TABLE: &str = "[okg.import]\naccount = \"work\"\nmailbox = \"Ada@Example.com\"\n";
const LIST: &str = "# folders\narchive\tBox / Old\n=archive\t1\n";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap()
}

/// A Drive in memory that answers as Google does: by sort, by time, in pages.
struct Fake {
    address: String,
    items: Vec<DriveItem>,
    /// The content by file id; a file without one is gone.
    content: BTreeMap<String, Result<Vec<u8>, ReadError>>,
    page: usize,
    /// Slices longer than this many seconds are called incomplete.
    whole_up_to: i64,
    calls: Mutex<Vec<String>>,
    /// From this call on, the call itself among them, the Drive holds these
    /// items: what its owner did in the meantime.
    then: Option<(String, Vec<DriveItem>)>,
    /// Files that belong to somebody else now, or are in the bin.
    lost: Vec<String>,
}

impl Fake {
    fn new() -> Fake {
        let mut fake = Fake {
            address: ME.into(),
            items: Vec::new(),
            content: BTreeMap::new(),
            page: 2,
            whole_up_to: i64::MAX,
            calls: Mutex::new(Vec::new()),
            then: None,
            lost: Vec::new(),
        };
        fake.folder("folder-box-1", "Box", TOP);
        fake.folder("folder-old-1", "Old", "folder-box-1");
        fake.folder("folder-deep1", "Deep", "folder-old-1");
        fake.file("file-000001", "Plan", DocKind::GoogleDoc, TOP, 3, "One.");
        fake.file(
            "file-000002",
            "Log",
            DocKind::Text,
            "folder-box-1",
            4,
            "Two.",
        );
        fake.file(
            "file-000003",
            "Aged",
            DocKind::Text,
            "folder-old-1",
            5,
            "No.",
        );
        fake.file(
            "file-000004",
            "Aged",
            DocKind::Csv,
            "folder-deep1",
            6,
            "No.",
        );
        fake.file(
            "file-000005",
            "Lost",
            DocKind::Text,
            "folder-gone1",
            7,
            "No.",
        );
        fake
    }

    fn folder(&mut self, id: &str, name: &str, parent: &str) {
        // Older than the window, as most folders are.
        let modified = Utc.with_ymd_and_hms(2019, 5, 1, 8, 0, 0).unwrap();
        self.items.push(DriveItem {
            id: id.into(),
            name: name.into(),
            kind: None,
            modified,
            size: None,
            parent: Some(parent.into()),
            link: String::new(),
        });
    }

    fn file(&mut self, id: &str, name: &str, kind: DocKind, parent: &str, month: u32, text: &str) {
        let modified = Utc.with_ymd_and_hms(2026, month, 2, 9, 0, 0).unwrap();
        self.items.push(DriveItem {
            id: id.into(),
            name: name.into(),
            kind: Some(kind),
            modified,
            size: kind.export().is_none().then_some(text.len() as u64),
            parent: Some(parent.into()),
            link: format!("https://drive.google.com/open?id={id}"),
        });
        let text = Ok(text.as_bytes().to_vec());
        self.content.insert(id.into(), text);
    }

    fn edit(&mut self, id: &str) -> &mut DriveItem {
        self.items.iter_mut().find(|i| i.id == id).unwrap()
    }

    /// Have the owner do `what` just before the call `call` is answered.
    fn at(&mut self, call: &str, what: impl FnOnce(&mut Fake)) {
        let before = self.items.clone();
        what(self);
        let after = std::mem::replace(&mut self.items, before);
        self.then = Some((call.into(), after));
    }

    /// What the Drive holds now.
    fn held(&self) -> &[DriveItem] {
        let calls = self.calls.lock().unwrap();
        match &self.then {
            Some((call, items)) if calls.contains(call) => items,
            _ => &self.items,
        }
    }

    fn calls(&self, kind: &str) -> usize {
        let calls = self.calls.lock().unwrap();
        calls.iter().filter(|c| c.starts_with(kind)).count()
    }

    fn note(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

#[async_trait]
impl DriveSource for Fake {
    async fn address(&self) -> Result<String, ReadError> {
        self.note("address".into());
        Ok(self.address.clone())
    }

    async fn top(&self) -> Result<String, ReadError> {
        self.note("top".into());
        Ok(TOP.into())
    }

    async fn list(
        &self,
        me: &str,
        what: Listing,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<DrivePage, ReadError> {
        assert_eq!(me, ME);
        self.note(format!("list {what:?}"));
        let span = after.timestamp()..before.timestamp();
        let all: Vec<_> = self
            .held()
            .iter()
            .filter(|i| i.kind.is_some() == (what == Listing::Files))
            .filter(|i| span.contains(&i.modified.timestamp()))
            .cloned()
            .collect();
        let from: usize = page.map_or(0, |p| p.parse().unwrap());
        let to = all.len().min(from + self.page);
        Ok(DrivePage {
            items: all[from..to].to_vec(),
            next: (to < all.len()).then(|| to.to_string()),
            incomplete: (before - after).num_seconds() > self.whole_up_to,
        })
    }

    async fn item(&self, me: &str, id: &str) -> Result<Option<DriveItem>, ReadError> {
        assert_eq!(me, ME);
        self.note(format!("item {id}"));
        if self.lost.iter().any(|l| l == id) {
            return Ok(None);
        }
        let item = self.held().iter().find(|i| i.id == id).cloned();
        item.map(Some).ok_or(ReadError::Missing)
    }

    async fn content(&self, id: &str, _kind: DocKind) -> Result<Vec<u8>, ReadError> {
        self.note(format!("content {id}"));
        let got = self.content.get(id).cloned();
        got.unwrap_or(Err(ReadError::Missing))
    }
}

/// A reader that gives the bytes of a PDF or Office file as they are.
fn shell(script: &str) -> Reader {
    Reader {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
        limit: Duration::from_secs(20),
        memory_mb: 1024,
    }
}

fn setup() -> Setup {
    Setup {
        reader: shell("/bin/cat \"$0\""),
        folders_again: Duration::from_secs(3600),
        tell: |_| {},
    }
}

/// An import as its owner does it: a real run without an accepted list gets
/// the one of a dry run just before it. The calls of that one do not count.
async fn import_with(
    root: &Path,
    args: &ImportDriveArgs,
    fake: &Fake,
    now: DateTime<Utc>,
    setup: &Setup,
) -> Result<(Report, Option<DriveError>), DriveError> {
    if args.dry_run || args.accepted.is_some() {
        return super::import(root, args, fake, now, setup).await;
    }
    let calls = fake.calls.lock().unwrap().clone();
    let list = root.with_file_name("accepted.txt");
    let dry = ImportDriveArgs {
        dry_run: true,
        list_file: Some(list.clone()),
        ..args.clone()
    };
    super::import(root, &dry, fake, now, setup).await?;
    *fake.calls.lock().unwrap() = calls;
    let args = ImportDriveArgs {
        accepted: Some(list),
        ..args.clone()
    };
    super::import(root, &args, fake, now, setup).await
}

async fn import(
    root: &Path,
    args: &ImportDriveArgs,
    fake: &Fake,
    now: DateTime<Utc>,
) -> Result<(Report, Option<DriveError>), DriveError> {
    import_with(root, args, fake, now, &setup()).await
}

thread_local! {
    /// The names that [`told`] was told in this test.
    static TOLD: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn told(name: &str) {
    TOLD.with(|t| t.borrow_mut().push(name.to_string()));
}

struct Root(TempDir);

impl Root {
    /// A root with one ready assistant, `one`, and its leave-out list.
    fn new() -> Root {
        let root = Root(tempfile::tempdir().unwrap());
        root.assistant("one", TABLE);
        root.private("list.txt", LIST);
        root
    }

    fn path(&self) -> PathBuf {
        self.0.path().canonicalize().unwrap().join("assistants")
    }

    fn beside(&self, name: &str) -> PathBuf {
        self.0.path().canonicalize().unwrap().join(name)
    }

    fn private(&self, name: &str, text: &str) {
        let path = self.beside(name);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(path, PermissionsExt::from_mode(0o600)).unwrap();
    }

    fn assistant(&self, name: &str, config: &str) {
        let home = self.path().join(name);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), config).unwrap();
    }

    fn args(&self) -> ImportDriveArgs {
        ImportDriveArgs {
            instance: "one".into(),
            account: "work".into(),
            leave_out: Some(self.beside("list.txt")),
            dry_run: false,
            list_file: None,
            accepted: None,
            try_again: false,
            remove_left_out: None,
            undo: None,
        }
    }

    fn dry(&self) -> ImportDriveArgs {
        ImportDriveArgs {
            dry_run: true,
            ..self.args()
        }
    }

    /// Write the list of a dry run, as the owner accepts it, and give the
    /// arguments of the real run with it.
    async fn accept(&self, fake: &Fake, name: &str) -> ImportDriveArgs {
        let list = self.beside(name);
        let mut args = self.dry();
        args.list_file = Some(list.clone());
        import(&self.path(), &args, fake, now()).await.unwrap();
        ImportDriveArgs {
            accepted: Some(list),
            ..self.args()
        }
    }

    /// Every file of the assistants, by path.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        walkdir::WalkDir::new(self.path())
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| (e.path().to_path_buf(), std::fs::read(e.path()).unwrap()))
            .collect()
    }

    /// The text of the documents of `one`, without the import's own records.
    fn entries(&self) -> Vec<String> {
        let folder = self.path().join("one/okg/documents");
        let files = self.files().into_iter();
        files
            .filter(|(p, _)| p.starts_with(&folder))
            .map(|(_, text)| String::from_utf8(text).unwrap())
            .collect()
    }

    async fn run(&self, fake: &Fake) -> Report {
        let got = import(&self.path(), &self.args(), fake, now()).await;
        let (report, stopped) = got.unwrap();
        assert!(stopped.is_none(), "{stopped:?}");
        report
    }

    async fn refused(&self, fake: &Fake, args: &ImportDriveArgs) -> DriveError {
        import(&self.path(), args, fake, now()).await.unwrap_err()
    }
}

/// No line of the output may hold a name, an address or text.
fn assert_counts_only(out: &str) {
    for word in ["@", "example", "Plan", "Log", "Aged", "Lost", "Box", "Old"] {
        assert!(!out.contains(word), "{word:?} in {out}");
    }
    assert!(!out.contains("file-0") && !out.contains(&sha256(ME)[..8]));
}
