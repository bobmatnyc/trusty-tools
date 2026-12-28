//! Tests of `ta okg import-mail` against a fake mailbox. No call leaves the
//! process; every name and address is invented. #14391

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use tempfile::TempDir;
use trusty_gworkspace::api::bulk::GmailPage;
use trusty_gworkspace::api::sent_mail::{FullMail, ReadError};

use super::{ImportMailArgs, ImportMailError, Report, SentMailSource, import, sha256, slices};
use crate::assistants::{
    AssistantHome, AssistantInstanceId, McpOverrides, MemoryConfig, write_memory_config,
    write_overrides,
};

mod text_tests;

const ME: &str = "ada@example.com";
const TABLE: &str = "[okg.import]\naccount = \"work\"\nmailbox = \"Ada@Example.com\"\n\
                     own = [\"ada@example.net\"]\n";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 15, 12, 0, 0).unwrap()
}

fn day(month: u32, day: u32) -> i64 {
    let at = Utc.with_ymd_and_hms(2026, month, day, 9, 0, 0).unwrap();
    at.timestamp_millis()
}

/// A mailbox in memory, with a page size and a list of the calls it got.
struct Fake {
    mailbox: String,
    mails: Vec<FullMail>,
    page: usize,
    calls: Mutex<Vec<String>>,
    /// Refuse every message after this many.
    limit: usize,
    /// Give the first page for every token.
    stuck: bool,
    /// Give this mail with another date than the listing went by.
    dated: Option<(&'static str, i64)>,
}

impl Fake {
    fn new(mails: Vec<FullMail>) -> Fake {
        Fake {
            mailbox: ME.into(),
            mails,
            page: 2,
            calls: Mutex::new(Vec::new()),
            limit: usize::MAX,
            stuck: false,
            dated: None,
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
impl SentMailSource for Fake {
    async fn mailbox(&self) -> Result<String, ReadError> {
        self.note("mailbox".into());
        Ok(self.mailbox.clone())
    }

    async fn list(
        &self,
        after: DateTime<Utc>,
        before: DateTime<Utc>,
        page: Option<&str>,
    ) -> Result<GmailPage, ReadError> {
        self.note("list".into());
        let span = after.timestamp_millis()..before.timestamp_millis();
        let all: Vec<_> = self
            .mails
            .iter()
            .filter(|m| span.contains(&m.at_ms))
            .map(|m| (m.id.clone(), None))
            .collect();
        let from: usize = match page {
            Some(p) if !self.stuck => p.parse().unwrap(),
            _ => 0,
        };
        let to = all.len().min(from + self.page);
        Ok(GmailPage {
            messages: all[from..to].to_vec(),
            next: (to < all.len()).then(|| to.to_string()),
        })
    }

    async fn message(&self, id: &str) -> Result<FullMail, ReadError> {
        if self.calls("message") >= self.limit {
            return Err(ReadError::Limited(429));
        }
        self.note(format!("message {id}"));
        let mail = self.mails.iter().find(|m| m.id == id).cloned();
        match mail {
            Some(m) if m.subject == "GONE" => Err(ReadError::Missing),
            Some(mut m) => {
                if let Some((_, at_ms)) = self.dated.filter(|(d, _)| *d == id) {
                    m.at_ms = at_ms;
                }
                Ok(m)
            }
            None => Err(ReadError::BadReply),
        }
    }
}

fn mail(id: &str, at_ms: i64, to: &str, text: &str) -> FullMail {
    FullMail {
        id: id.into(),
        sent: true,
        at_ms,
        subject: format!("Subject {id}"),
        from: format!("Ada <{ME}>"),
        recipients: vec![to.into()],
        plain: Some(text.into()),
        html: None,
        undecoded: false,
    }
}

fn mails() -> Vec<FullMail> {
    let bo = "\"Marsh, Bo\" <Bo@Example.org>";
    let mut out = vec![
        mail("a1", day(3, 1), bo, "Hello Bo."),
        mail("a2", day(3, 2), "cy@example.org, ada@example.net", "Both."),
        mail("a3", day(3, 3), bo, "Again."),
        mail("b1", day(11, 30), bo, "Fourth."),
    ];
    out[1].recipients.push("Bo Marsh <bo@example.org>".into());
    out
}

struct Root(TempDir);

impl Root {
    /// A root with one ready assistant, `one`.
    fn new() -> Root {
        let root = Root(tempfile::tempdir().unwrap());
        root.assistant("one", TABLE);
        root
    }

    fn path(&self) -> PathBuf {
        self.0.path().canonicalize().unwrap()
    }

    fn assistant(&self, name: &str, config: &str) {
        let home = self.path().join(name);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(home.join("config.toml"), config).unwrap();
    }

    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut out = BTreeMap::new();
        let mut open = vec![self.path()];
        while let Some(dir) = open.pop() {
            for e in std::fs::read_dir(dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    open.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    out.insert(path, bytes);
                }
            }
        }
        out
    }

    fn okg(&self, file: &str) -> String {
        std::fs::read_to_string(self.path().join("one/okg").join(file)).unwrap()
    }

    async fn run(&self, fake: &Fake) -> Result<Report, ImportMailError> {
        self.run_with(fake, &args("one")).await
    }

    async fn run_with(
        &self,
        fake: &Fake,
        args: &ImportMailArgs,
    ) -> Result<Report, ImportMailError> {
        import(&self.path(), args, fake, now()).await
    }
}

fn args(instance: &str) -> ImportMailArgs {
    ImportMailArgs {
        instance: instance.into(),
        account: "work".into(),
        takeover: Vec::new(),
        dry_run: false,
    }
}

fn person(slug: &str, address: &str) -> String {
    format!("people/{slug}-{}", &sha256(address)[..8])
}

/// No line of the output may hold a name, an address or text of a mail.
fn assert_counts_only(out: &str) {
    for word in ["@", "example", "Marsh", "marsh", "Subject", "Hello", "Ada"] {
        assert!(!out.contains(word), "{word:?} in {out}");
    }
    assert!(!out.contains(&sha256(ME)[..8]), "{out}");
}

#[tokio::test]
async fn the_sent_mail_becomes_mails_people_and_relations() {
    let root = Root::new();
    let fake = Fake::new(mails());
    let report = root.run(&fake).await.unwrap();
    assert_eq!(
        report.to_string(),
        "okg import-mail: done\n\
         mails: listed=4 new=4 changed=0 unchanged=0 left_out=0\n\
         people: new=2 changed=0 unchanged=0 left_out=0\n\
         relations: 5"
    );
    let bo = person("marsh-bo", "bo@example.org");
    let mail = root.okg("mail/2026-03/a1.md");
    assert!(mail.contains(&format!("[[{bo}]]")));
    assert!(mail.contains("trust: untrusted-external"));
    assert!(mail.ends_with("\nHello Bo.\n"));
    let bo = root.okg(&format!("{bo}.md"));
    assert!(bo.contains("title: Marsh, Bo") && bo.contains("- Bo Marsh"));
    assert!(bo.contains("address: 4, from 2026-03-01 to 2026-11-30."));
    // The owner's other address is no person.
    let people = std::fs::read_dir(root.path().join("one/okg/people")).unwrap();
    assert_eq!(people.count(), 2);
    // `ta okg` reads the relation back.
    let okg = crate::okg_read::Okg::open(&root.path(), "one");
    assert!(okg.is_ok());

    // An unchanged second run reads no mail and writes nothing.
    let before = root.files();
    let again = Fake::new(mails());
    let report = root.run(&again).await.unwrap();
    assert_eq!((report.listed, report.counts.mails.unchanged), (4, 4));
    assert_eq!(report.counts.relations, 5);
    assert_eq!(again.calls("message"), 0);
    assert_eq!(root.files(), before);
}

/// Why: #14537: a hidden mail is not read again, and nobody comes back
/// without a line of the report.
#[tokio::test]
async fn a_hidden_mail_is_not_read_and_a_person_who_comes_back_is_reported() {
    let root = Root::new();
    let mut sent = mails();
    let (last, first) = (sent.pop().unwrap(), sent.remove(0));
    root.run(&Fake::new(vec![first.clone()])).await.unwrap();
    let id = person("marsh-bo", "bo@example.org");
    let bo = format!("{id}.md");
    for file in ["mail/2026-03/a1.md", bo.as_str()] {
        let text = root.okg(file);
        let text = text.replacen("---\n", "---\nsource_status: deleted\n", 1);
        std::fs::write(root.path().join("one/okg").join(file), text).unwrap();
    }
    let mut dry = args("one");
    dry.dry_run = true;
    let fake = Fake::new(vec![first.clone(), last.clone()]);
    let report = root.run_with(&fake, &dry).await.unwrap().to_string();
    assert!(report.contains(&format!("\nwould come back: {id}\n")));
    assert!(root.okg(&bo).contains("source_status"));

    let fake = Fake::new(vec![first.clone(), last.clone()]);
    let report = root.run(&fake).await.unwrap().to_string();
    let want = format!(
        "okg import-mail: done\n\
         mails: listed=2 new=1 changed=0 unchanged=0 left_out=1\n\
         people: new=0 changed=1 unchanged=0 left_out=0\n\
         relations: 1\n\
         came back: {id}\n\
         left out: 1 mails, hidden in the tree"
    );
    assert_eq!(report, want);
    // A second run brings nobody back, so it lists nobody.
    let again = Fake::new(vec![first, last]);
    let report = root.run(&again).await.unwrap().to_string();
    assert_counts_only(&report);
    assert_eq!(fake.calls("message a1"), 0);
    assert_eq!(fake.calls("message"), 1);
    let bo = root.okg(&bo);
    assert!(!bo.contains("source_status"));
    assert!(bo.contains("address: 1, from 2026-11-30 to 2026-11-30."));
}

#[tokio::test]
async fn another_mailbox_is_refused_before_the_first_listing() {
    let root = Root::new();
    let before = root.files();
    let mut fake = Fake::new(mails());
    fake.mailbox = "bea@example.com".into();
    let e = root.run(&fake).await.unwrap_err();
    assert!(matches!(e, ImportMailError::WrongMailbox));
    assert!(e.is_refusal());
    assert_counts_only(&e.to_string());
    assert_eq!(*fake.calls.lock().unwrap(), vec!["mailbox".to_string()]);
    assert_eq!(root.files(), before);
}

#[tokio::test]
async fn the_config_table_is_required_and_names_the_account() {
    let fake = Fake::new(mails());
    for config in [
        "",
        "[okg.import]\naccount = \"work\"\n",
        "[okg.import]\nmailbox = \"ada@example.com\"\n",
        "[okg.import]\naccount = \"work\"\nmailbox = \"ada\"\n",
        &format!("{TABLE}months = 0\n"),
        &format!("{TABLE}month = 3\n"),
        "[okg.import\n",
    ] {
        let root = Root(tempfile::tempdir().unwrap());
        root.assistant("one", config);
        let e = root.run(&fake).await.unwrap_err();
        assert!(matches!(e, ImportMailError::Settings), "{config}: {e}");
        for key in ["account", "mailbox", "own", "months"] {
            assert!(e.to_string().contains(key));
        }
        assert_counts_only(&e.to_string());
    }
    let root = Root::new();
    let mut other = args("one");
    other.account = "home".into();
    let e = root.run_with(&fake, &other).await.unwrap_err();
    assert!(matches!(e, ImportMailError::OtherAccount));
    let e = root.run_with(&fake, &args("two")).await.unwrap_err();
    assert!(matches!(e, ImportMailError::UnknownInstance));
    assert_eq!(fake.calls(""), 0);
}

#[tokio::test]
async fn one_mailbox_serves_one_assistant() {
    let root = Root::new();
    let fake = Fake::new(mails());
    root.run(&fake).await.unwrap();
    let asked = fake.calls("");

    // Another name of the sign-in, the same mailbox: the source list tells.
    root.assistant("two", &TABLE.replace("work", "work-again"));
    let mut second = args("two");
    second.account = "work-again".into();
    let e = root.run_with(&fake, &second).await.unwrap_err();
    assert!(matches!(&e, ImportMailError::Taken(name) if name == "one"));
    assert_counts_only(&e.to_string());
    assert!(!root.path().join("two/okg").exists());

    // The same sign-in in two configs, before any import.
    let fresh = Root::new();
    fresh.assistant("two", &TABLE.replace("Ada@", "bea@"));
    let e = fresh.run(&fake).await.unwrap_err();
    assert!(matches!(&e, ImportMailError::Taken(name) if name == "two"));

    // One that cannot be checked is not taken for free.
    let fresh = Root::new();
    fresh.assistant("two", "[okg\n");
    let e = fresh.run(&fake).await.unwrap_err();
    assert!(matches!(&e, ImportMailError::Unchecked(name) if name == "two"));

    // A changed config does not mix two mailboxes in one tree.
    root.assistant("two", "");
    root.assistant("one", &TABLE.replace("Ada@", "bea@"));
    let e = root.run(&fake).await.unwrap_err();
    assert!(matches!(e, ImportMailError::OtherMailboxInTree));
    assert_eq!(fake.calls(""), asked);
}

#[tokio::test]
async fn a_window_with_more_than_five_thousand_mails_is_read_whole() {
    let root = Root::new();
    let mut fake = Fake::new(Vec::new());
    fake.page = 500;
    fake.mails = (0..5_201)
        .map(|n| {
            let mut m = mail(&format!("m{n}"), day(5, 1) + n, "", "");
            m.recipients.clear();
            m
        })
        .collect();
    let mut dry = args("one");
    dry.dry_run = true;
    let report = root.run_with(&fake, &dry).await.unwrap();
    assert_eq!((report.listed, report.counts.mails.new), (5_201, 5_201));
    assert_eq!(fake.calls("message"), 5_201);
}

#[tokio::test]
async fn mail_that_is_not_the_owners_is_left_out_and_counted() {
    let root = Root::new();
    let mut all = mails();
    all[0].sent = false;
    all[1].from = "Eve <eve@example.org>".into();
    all[2].subject = "GONE".into();
    all.push(mail("x/../y", day(11, 29), "bo@example.org", "Bad id."));
    all.push(mail("c1", day(11, 28), "bo@example.org", ""));
    all[5].undecoded = true;
    let report = root.run(&Fake::new(all)).await.unwrap();
    assert_eq!((report.listed, report.counts.mails.new), (6, 1));
    let out = report.to_string();
    for reason in [
        "1 mails, not sent mail",
        "1 mails, sent from an address the config does not name",
        "1 mails, deleted since it was listed",
        "1 mails, not readable",
        "1 mails, its text cannot be decoded",
    ] {
        assert!(out.contains(&format!("left out: {reason}")), "{out}");
    }
    assert_counts_only(&out);
}

/// #14482: an entry of another month would be out of the reach of a restart.
#[tokio::test]
async fn a_mail_dated_outside_the_asked_slice_is_left_out() {
    let march = Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap();
    let first = march.timestamp_millis();
    let april = Utc.with_ymd_and_hms(2026, 4, 1, 0, 0, 0).unwrap();
    let end = april.timestamp_millis();
    for (at_ms, new) in [
        (first, 4),
        (end - 1, 4),
        (first - 1, 3),
        (end, 3),
        (day(11, 1), 3),
        (0, 3),
    ] {
        let root = Root::new();
        let mut fake = Fake::new(mails());
        fake.dated = Some(("a1", at_ms));
        let report = root.run(&fake).await.unwrap();
        assert_eq!((report.listed, report.counts.mails.new), (4, new));
        let left = "\nleft out: 1 mails, its own date is outside the time asked for";
        assert_eq!(report.to_string().contains(left), new == 3, "{at_ms}");
    }
}

/// #14521: the text reaches the rule from the plain and from the HTML body.
#[tokio::test]
async fn an_unsubscribe_click_makes_no_person_and_is_counted() {
    let root = Root::new();
    let text = "This message was automatically generated by Gmail.\r\n";
    let mut all = mails();
    all.push(mail("u1", day(4, 1), "x1@example.com", text));
    all.push(mail("u2", day(4, 2), "x2@example.com", ""));
    all[5].plain = None;
    all[5].html = Some(format!("<div dir=\"ltr\">{text}</div>"));
    all.push(mail("u3", day(4, 3), "bounces+12345@example.com", "Hi."));
    let report = root.run(&Fake::new(all)).await.unwrap();
    assert_eq!((report.counts.mails.new, report.counts.people.new), (7, 2));
    let out = report.to_string();
    for line in [
        "people: new=2 changed=0 unchanged=0 left_out=3",
        "left out: 2 people, only in an automatic unsubscribe mail",
        "left out: 1 people, a bounce address",
    ] {
        assert!(out.contains(line), "{out}");
    }
    assert_counts_only(&out);
}

#[tokio::test]
async fn a_tagged_own_address_is_the_owner() {
    let root = Root::new();
    let to = "Ada+notes@example.com, ada+x@example.net, bo+boat@example.org";
    let mut sent = mail("a1", day(3, 1), to, "To myself.");
    sent.from = "ada+work@example.com".into();
    let report = root.run(&Fake::new(vec![sent])).await.unwrap();
    assert_eq!(report.counts.mails.new, 1);
    // The tag of another person's address is part of it.
    assert_eq!((report.counts.people.new, report.counts.relations), (1, 1));
    let bo = person("bo-boat-example-org", "bo+boat@example.org");
    let bo = root.okg(&format!("{bo}.md"));
    assert!(bo.contains("bo+boat@example.org"));
}

#[tokio::test]
async fn a_dry_run_gives_the_same_counts_and_writes_nothing() {
    let root = Root::new();
    let before = root.files();
    let mut dry = args("one");
    dry.dry_run = true;
    let tried = root.run_with(&Fake::new(mails()), &dry).await.unwrap();
    assert_eq!(root.files(), before);
    assert!(!root.path().join("one/okg").exists());
    assert!(tried.to_string().contains("dry run, nothing was written"));
    let done = root.run(&Fake::new(mails())).await.unwrap();
    assert_eq!((tried.listed, tried.counts), (done.listed, done.counts));
}

#[tokio::test]
async fn a_run_stopped_by_a_rate_limit_goes_on_to_the_same_tree() {
    let clean = Root::new();
    clean.run(&Fake::new(mails())).await.unwrap();
    let entries = |root: &Root| -> BTreeMap<PathBuf, Vec<u8>> {
        let base = root.path();
        let own = Path::new("one/okg/_sources");
        root.files()
            .into_iter()
            .map(|(p, b)| (p.strip_prefix(&base).unwrap().to_path_buf(), b))
            .filter(|(p, _)| !p.starts_with(own))
            .collect()
    };
    for limit in 0..4 {
        let root = Root::new();
        let mut fake = Fake::new(mails());
        fake.limit = limit;
        let e = root.run(&fake).await.unwrap_err();
        assert!(matches!(
            e,
            ImportMailError::Google(ReadError::Limited(429))
        ));
        assert!(!e.is_refusal());
        assert_counts_only(&e.to_string());
        root.run(&Fake::new(mails())).await.unwrap();
        assert_eq!(entries(&root), entries(&clean), "stopped after {limit}");
    }
    let mut fake = Fake::new(mails());
    fake.stuck = true;
    let e = Root::new().run(&fake).await.unwrap_err();
    assert!(matches!(e, ImportMailError::SamePage));
}

#[tokio::test]
async fn a_takeover_list_is_read_for_its_own_assistant() {
    let root = Root::new();
    let old = "---\ntype: \"Message\"\ntitle: \"Subject a1\"\nsource_id: \"earlier\"\n---\n\nHi.\n";
    let at = root.path().join("one/okg/mail/2026-03");
    std::fs::create_dir_all(&at).unwrap();
    std::fs::write(at.join("a1.md"), old).unwrap();
    let list = root.path().join("written.jsonl");
    let mut taken = args("one");
    taken.takeover = vec![list.clone()];
    let row = |who: &str| {
        format!(
            "{{\"assistant\": \"{who}\", \"id\": \"mail/2026-03/a1\", \"sha256\": \"{}\"}}\n",
            sha256(old)
        )
    };
    let row_without_end = row("one").trim_end().to_string();
    let fake = Fake::new(mails());
    std::fs::write(&list, "a word\n").unwrap();
    let e = root.run_with(&fake, &taken).await.unwrap_err();
    assert!(matches!(e, ImportMailError::Takeover));
    for others in [row("two"), String::new(), row_without_end] {
        std::fs::write(&list, others).unwrap();
        let e = root.run_with(&fake, &taken).await.unwrap_err();
        assert!(matches!(e, ImportMailError::TakeoverOfOthers));
        assert!(e.is_refusal() && e.to_string().contains("names no entry"));
    }
    // Also beside a list that does name one.
    let good = root.path().join("good.jsonl");
    std::fs::write(&good, row("one")).unwrap();
    taken.takeover.push(good);
    let e = root.run_with(&fake, &taken).await.unwrap_err();
    assert!(matches!(e, ImportMailError::TakeoverOfOthers));
    taken.takeover.pop();
    assert_eq!(fake.calls(""), 0);
    std::fs::write(&list, row("two") + &row("one")).unwrap();
    let report = root.run_with(&fake, &taken).await.unwrap();
    let mails = &report.counts.mails;
    assert_eq!((mails.new, mails.changed, mails.unchanged), (3, 0, 1));
    assert_eq!(root.okg("mail/2026-03/a1.md"), old);
    assert_eq!(fake.calls("message a1"), 0);
}

/// The two lists as the two scripts write them: the second one replaced a
/// person of the first, says so in `before`, and its hash is the live one.
#[tokio::test]
async fn any_hash_of_any_takeover_list_counts() {
    let bo = person("bo", "bo@example.org");
    let entry = |last: &str, n: usize| {
        format!(
            "---\ntype: \"Person\"\ntitle: \"Bo\"\naddresses:\n  - \"bo@example.org\"\n\
             source_id: \"sent-mail-2026-07\"\nsource_kind: \"gmail\"\n\
             source_item_id: \"to:bo@example.org\"\nsource_timestamp: \"{last}\"\n\
             trust: \"untrusted-external\"\n---\n\n\
             Mails sent to this address: {n}, from 2026-03-01 to {last}.\n"
        )
    };
    let message = |id: &str, source: &str, at: &str| {
        format!(
            "---\ntype: \"Message\"\ntitle: \"Subject {id}\"\nsource_id: \"{source}\"\n\
             source_kind: \"gmail\"\nsource_item_id: \"{id}\"\nsource_timestamp: \"{at}\"\n\
             trust: \"untrusted-external\"\nsent_to:\n  - \"[[{bo}]]\"\n---\n\nHi.\n"
        )
    };
    let (first, second) = (entry("2026-03-01", 1), entry("2026-03-03", 2));
    let (a1, a3) = ("mail/2026-03/a1", "mail/2026-03/a3");
    let one = message("a1", "sent-mail-2026-07", "2026-03-01T04:00:00-05:00");
    let three = message("a3", "sent-mail", "2026-03-03T09:00:00+00:00");
    let row = |id: &str, text: &str, more: &str| {
        let sha = sha256(text);
        format!("{{\"assistant\": \"one\", \"id\": \"{id}\", \"sha256\": \"{sha}\"{more}}}\n")
    };
    let before = format!(", \"before\": \"{}\"", sha256(&first));
    let july = row(&bo, &first, "") + &row(a1, &one, "");
    let today = row(&bo, &second, &before) + &row(a3, &three, "");
    let files = [(bo.as_str(), &second), (a1, &one), (a3, &three)];
    let mut sent = mails();
    sent.retain(|m| ["a1", "a3"].contains(&m.id.as_str()));

    for turned in [false, true] {
        let root = Root::new();
        for (id, text) in files {
            let path = root.path().join(format!("one/okg/{id}.md"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        let mut taken = args("one");
        for (name, rows) in [("written.jsonl", &july), ("sent.jsonl", &today)] {
            let path = root.path().join(name);
            std::fs::write(&path, rows).unwrap();
            taken.takeover.push(path);
        }
        if turned {
            taken.takeover.reverse();
        }
        let fake = Fake::new(sent.clone());
        let report = root.run_with(&fake, &taken).await.unwrap();
        assert_eq!(
            report.to_string(),
            "okg import-mail: done\n\
             mails: listed=2 new=0 changed=0 unchanged=2 left_out=0\n\
             people: new=0 changed=0 unchanged=1 left_out=0\n\
             relations: 2"
        );
        assert_eq!(fake.calls("message"), 0);
        for (id, text) in files {
            assert_eq!(&root.okg(&format!("{id}.md")), text);
        }
        let people = std::fs::read_dir(root.path().join("one/okg/people")).unwrap();
        assert_eq!(people.count(), 1);
    }
}

/// The list the repair of #14461 writes: a changed file with its new hash, a
/// merged one with its last hash and `removed`.
#[tokio::test]
async fn a_repaired_entry_is_updated_and_a_merged_one_does_not_come_back() {
    let root = Root::new();
    let kept = person("person-example-com", "person@example.com");
    let gone = person("person-example-com", "'person@example.com");
    let text = format!(
        "---\ntype: \"Person\"\ntitle: \"person@example.com\"\naliases:\n  \
         - \"'person@example.com\"\naddresses:\n  - \"person@example.com\"\n\
         source_id: \"sent-mail-2026-07\"\nsource_kind: \"gmail\"\n\
         source_item_id: \"to:person@example.com\"\nsource_timestamp: \"2026-02-01\"\n\
         trust: \"untrusted-external\"\nmerged_from:\n  - \"{gone}\"\n\
         name_status: \"unknown\"\n---\n\n\
         Mails sent to this address: 0, from 2026-02-01 to 2026-02-01.\n\nA fact.\n"
    );
    let path = root.path().join(format!("one/okg/{kept}.md"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &text).unwrap();
    let row = |id: &str, text: &str, removed: bool| {
        let sha = sha256(text);
        format!(
            "{{\"assistant\": \"one\", \"id\": \"{id}\", \"sha256\": \"{sha}\", \
             \"before\": \"{sha}\", \"removed\": {removed}}}\n"
        )
    };
    let list = root.path().join("names.jsonl");
    std::fs::write(&list, row(&kept, &text, false) + &row(&gone, "old", true)).unwrap();
    let mut taken = args("one");
    taken.takeover.push(list);
    let sent = vec![
        mail("a1", day(3, 1), "'person@example.com", "One."),
        mail(
            "b1",
            day(4, 1),
            "=?utf-8?Q?S=C3=A4mple_Person?= <'person@example.com'>",
            "Two.",
        ),
    ];
    let report = root
        .run_with(&Fake::new(sent.clone()), &taken)
        .await
        .unwrap();
    let people = &report.counts.people;
    assert_eq!((people.new, people.changed), (0, 1));
    assert!(people.left.is_empty(), "{:?}", people.left);
    let entries = std::fs::read_dir(root.path().join("one/okg/people")).unwrap();
    assert_eq!(entries.count(), 1);
    let now = root.okg(&format!("{kept}.md"));
    assert!(now.contains("title: S\u{e4}mple Person\n"), "{now}");
    assert!(now.contains("address: 2, from 2026-03-01 to 2026-04-01.\n\nA fact.\n"));
    assert!(now.contains(&gone) && !now.contains("name_status"), "{now}");
    for id in ["mail/2026-03/a1.md", "mail/2026-04/b1.md"] {
        assert!(root.okg(id).contains(&format!("[[{kept}]]")));
    }
    // A second run writes nothing, with the list or without it.
    let before = root.files();
    let fake = Fake::new(sent);
    root.run_with(&fake, &taken).await.unwrap();
    root.run(&fake).await.unwrap();
    assert_eq!(fake.calls("message"), 0);
    assert_eq!(root.files(), before);
}

#[tokio::test]
async fn a_link_in_the_path_is_refused_before_any_call() {
    use std::os::unix::fs::symlink;
    let other = Root::new();
    std::fs::create_dir_all(other.path().join("one/okg")).unwrap();
    let kept = other.files();
    for link in ["one", "one/okg"] {
        let root = Root::new();
        let at = root.path().join(link);
        if link == "one" {
            std::fs::remove_dir_all(&at).unwrap();
        }
        symlink(other.path().join(link), &at).unwrap();
        let fake = Fake::new(mails());
        let e = root.run(&fake).await.unwrap_err();
        assert!(matches!(e, ImportMailError::Link), "{link}: {e}");
        assert_eq!(fake.calls(""), 0);
    }
    assert_eq!(other.files(), kept);
}

#[test]
fn the_window_is_cut_into_calendar_months() {
    let got = slices(2, now());
    let at = |m, d, h| Utc.with_ymd_and_hms(2026, m, d, h, 0, 0).unwrap();
    assert_eq!(
        got,
        vec![
            (at(10, 15, 12), at(11, 1, 0)),
            (at(11, 1, 0), at(12, 1, 0)),
            (at(12, 1, 0), at(12, 15, 12)),
        ]
    );
    assert_eq!(slices(12, now()).len(), 13);
}

/// Why: the command reads its addresses from a file other commands rewrite.
#[test]
fn a_rewrite_of_the_config_keeps_the_import_table() {
    let root = Root::new();
    let id = AssistantInstanceId::new("one").unwrap();
    let home = AssistantHome::under(root.path(), id);
    write_memory_config(&home, &MemoryConfig::default()).unwrap();
    write_overrides(&home, &McpOverrides::default()).unwrap();
    let settings = super::settings(&home).unwrap();
    assert_eq!(settings.account, "work");
    assert_eq!(settings.mailbox, ME);
    assert_eq!(settings.own, vec!["ada@example.net".to_string()]);
    assert_eq!(settings.months, 12);
}
