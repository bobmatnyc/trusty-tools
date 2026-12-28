//! Tests of the sent-mail writer. All names and addresses are invented. #14391

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use chrono::TimeZone;
use serde_yaml::Value;

use super::entry::strings;
use super::*;
use crate::build::registry::{ConnectorParams, Locator};
use crate::bundle::ops::fail;
use crate::bundle::tree::read_tree;

const BO: &str = "people/bo-marsh-";
/// The text of a person the first import wrote, below its first line.
const JULY_TEXT: &str = "Bo runs the boat yard.\n\nMet in spring.";

fn now() -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339("2026-12-01T10:00:00Z").unwrap()
}

fn store() -> SourceSpec {
    let mut params = ConnectorParams::new();
    params.insert("account", toml::Value::String("work".into()));
    let locator = Locator::Connector {
        kind: "gmail".into(),
        params,
    };
    SourceSpec::new("sent-mail-0a1b2c3d", Some("mail"), locator, "2026-12-01")
}

fn mail(id: &str, month: u32, day: u32, to: &[(&str, &str)], body: &str) -> SentMail {
    SentMail {
        id: id.into(),
        at: Utc.with_ymd_and_hms(2026, month, day, 9, 30, 0).unwrap(),
        subject: format!("Subject {id}"),
        to: to
            .iter()
            .map(|(n, a)| (n.to_string(), a.to_string()))
            .collect(),
        text: body.into(),
    }
}

/// Three months of mails to two people; the last mail names nobody.
fn months() -> Vec<Vec<SentMail>> {
    let bo = ("Bo Marsh", "bo@example.org");
    vec![
        vec![
            mail("a1", 6, 2, &[bo, ("", "cy@example.org")], "First."),
            mail("a2", 6, 9, &[("Rowan Marsh", "bo@example.org")], "Second."),
            mail("a3", 6, 9, &[bo], "Third."),
        ],
        vec![mail("b1", 7, 4, &[("Cy Dunn", "cy@example.org")], "")],
        vec![
            mail("c1", 8, 1, &[bo], "Last."),
            mail("c2", 8, 2, &[], "Note."),
        ],
    ]
}

struct Place {
    _tmp: tempfile::TempDir,
    home: PathBuf,
}

impl Place {
    fn new() -> Place {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        Place { _tmp: tmp, home }
    }

    fn tree(&self) -> PathBuf {
        self.home.join("kb")
    }

    fn path(&self, id: &str) -> PathBuf {
        self.tree().join(format!("{id}.md"))
    }

    fn text(&self, id: &str) -> String {
        std::fs::read_to_string(self.path(id)).unwrap()
    }

    fn put(&self, id: &str, text: &str) {
        let path = self.path(id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn concept(&self, id: &str) -> Concept {
        parse_concept(ConceptId::parse(id).unwrap(), &self.text(id))
            .unwrap()
            .0
    }

    fn open(&self, takeover: &Takeover, dry: bool) -> SentMailImport {
        SentMailImport::open(&self.home, "kb", store(), takeover, dry, now()).unwrap()
    }

    fn run(&self, months: &[Vec<SentMail>]) -> Counts {
        self.try_run(months, &BTreeMap::new(), false).unwrap()
    }

    fn try_run(
        &self,
        months: &[Vec<SentMail>],
        takeover: &Takeover,
        dry: bool,
    ) -> Result<Counts, OkfError> {
        let mut run = SentMailImport::open(&self.home, "kb", store(), takeover, dry, now())?;
        for month in months {
            let mut slice = Vec::new();
            for m in month {
                if run.wants(&m.id)? {
                    slice.push(m.clone());
                }
            }
            run.apply(&slice)?;
        }
        run.finish()
    }

    /// Every file under the home, by path, with its bytes.
    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(&self.home)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                let rel = e.path().strip_prefix(&self.home).unwrap();
                (
                    rel.to_string_lossy().into_owned(),
                    std::fs::read(e.path()).unwrap(),
                )
            })
            .collect()
    }

    /// The tree a reader sees: every file outside the import's own folder.
    fn entries(&self) -> BTreeMap<String, Vec<u8>> {
        let mut files = self.files();
        files.retain(|path, _| !path.starts_with("kb/_sources"));
        files
    }

    fn person(&self, start: &str) -> String {
        let ids: Vec<String> = read_tree(&self.home, "kb")
            .unwrap()
            .entries
            .iter()
            .map(|e| e.id.as_str().to_string())
            .filter(|id| id.starts_with(start))
            .collect();
        assert_eq!(ids.len(), 1, "{ids:?}");
        ids[0].clone()
    }
}

fn sha(text: &str) -> String {
    hex(text)
}

fn tally(new: usize, changed: usize, unchanged: usize) -> Tally {
    Tally {
        new,
        changed,
        unchanged,
        left: BTreeMap::new(),
    }
}

/// A home with one mail and one person of the first import, in its form, and
/// the list of what it wrote.
fn july() -> (Place, Takeover, String) {
    let place = Place::new();
    let person = format!("{BO}{}", &sha("bo@example.org")[..8]);
    // Another title than the mails give, so another slug than today's rule.
    let person = person.replace("bo-marsh", "bo-of-the-yard");
    place.put(
        &person,
        &format!(
            "---\ntype: \"Person\"\ntitle: \"Bo of the Yard\"\naliases:\n  - \"Bo Marsh\"\n\
             addresses:\n  - \"bo@example.org\"\nsource_id: \"sent-mail-2026-07\"\n\
             source_kind: \"gmail\"\nsource_item_id: \"to:bo@example.org\"\n\
             source_timestamp: \"2026-06-02\"\ntrust: \"untrusted-external\"\nsources:\n  \
             - \"an earlier crawl\"\nmember_of:\n  - \"[[organizations/yard]]\"\nmentions:\n  \
             - \"[[events/launch]]\"\n---\n\nMails sent to this address: 1, from 2026-06-02 \
             to 2026-06-02.\n\n{JULY_TEXT}\n"
        ),
    );
    // In the month of another time zone: the ID stays.
    let mail = "mail/2026-05/a1";
    place.put(
        mail,
        &format!(
            "---\ntype: \"Message\"\ntitle: \"Subject a1\"\nsource_id: \"sent-mail-2026-07\"\n\
             source_kind: \"gmail\"\nsource_item_id: \"a1\"\nsource_timestamp: \
             \"2026-06-02T09:30:00Z\"\ntrust: \"untrusted-external\"\nsent_to:\n  - \
             \"[[{person}]]\"\n---\n\nFirst.\n"
        ),
    );
    let list = [person.as_str(), mail]
        .iter()
        .map(|id| (id.to_string(), BTreeSet::from([sha(&place.text(id))])))
        .collect();
    (place, list, person)
}

/// One entry as both scripts write it: quoted values, lists in block form,
/// one empty line, the text, one line end.
fn scripted(fields: &[(&str, &str)], lists: &[(&str, &[&str])], body: &str) -> String {
    let mut out = String::from("---\n");
    for (key, value) in fields {
        out += &format!("{key}: \"{value}\"\n");
    }
    for (key, all) in lists.iter().filter(|(_, all)| !all.is_empty()) {
        out += &format!("{key}:\n");
        for value in *all {
            out += &format!("  - \"{value}\"\n");
        }
    }
    format!("{out}---\n\n{body}\n")
}

fn scripted_mail(source: &str, id: &str, at: &str, to: &[&str], body: &str) -> String {
    let title = format!("Subject  {id} \\\"as sent\\\"");
    let to: Vec<String> = to.iter().map(|p| format!("[[{p}]]")).collect();
    let to: Vec<&str> = to.iter().map(String::as_str).collect();
    scripted(
        &[
            ("type", "Message"),
            ("title", &title),
            ("source_id", source),
            ("source_kind", "gmail"),
            ("source_item_id", id),
            ("source_timestamp", at),
            ("trust", "untrusted-external"),
        ],
        &[("sent_to", to.as_slice())],
        body,
    )
}

fn scripted_person(source: &str, name: &str, address: &str, last: &str, body: &str) -> String {
    let item = format!("to:{address}");
    let reference: &[&str] = match source {
        "sent-mail" => &["own sent mail, read December 2026"],
        _ => &["24 July 2026 crawl, own sent mail"],
    };
    let member: &[&str] = match source {
        "sent-mail" => &[],
        _ => &["[[organizations/yard]]"],
    };
    let head = format!("---\ntype: \"Person\"\ntitle: \"{name}\"\n");
    let lists = "aliases:\n  - \"An Alias\"\naddresses:\n";
    let rest = scripted(
        &[
            ("source_id", source),
            ("source_kind", "gmail"),
            ("source_item_id", &item),
            ("source_timestamp", last),
            ("trust", "untrusted-external"),
        ],
        &[("sources", reference), ("member_of", member)],
        body,
    );
    let rest = rest.strip_prefix("---\n").unwrap();
    format!("{head}{lists}  - \"{address}\"\n{rest}")
}

/// A tree both scripts wrote, their two lists as one, and the same mails as
/// this import reads them: with other names, times and texts.
fn both_scripts() -> (Place, Takeover, Vec<Vec<SentMail>>) {
    let place = Place::new();
    let id = |slug: &str, address: &str| format!("people/{slug}-{}", &sha(address)[..8]);
    let bo = id("bo-of-the-yard", "bo@example.org");
    let cy = id("cy-dunn", "cy@example.org");
    let july = "sent-mail-2026-07";
    let line = |n: u32, last: &str| {
        format!("Mails sent to this address: {n}, from 2026-06-02 to {last}.\n\n{JULY_TEXT}")
    };
    let mut list = Takeover::new();
    // The July file of Bo, which the second script then replaced.
    let first = line(1, "2026-06-02");
    let old = scripted_person(july, "Bo", "bo@example.org", "2026-06-02", &first);
    list.entry(bo.clone()).or_default().insert(sha(&old));
    let second = line(2, "2026-07-01");
    let files = [
        (
            bo.clone(),
            scripted_person(july, "Bo", "bo@example.org", "2026-07-01", &second),
        ),
        (
            cy.clone(),
            scripted_person(
                "sent-mail",
                "Cy Dunn",
                "cy@example.org",
                "2026-07-01",
                "Mails sent to this address: 1, from 2026-07-01 to 2026-07-01.",
            ),
        ),
        (
            // Late in the evening, local time: the next day in UTC.
            "mail/2026-06/a1".to_string(),
            scripted_mail(
                july,
                "a1",
                "2026-06-02T23:30:00-04:00",
                &[&bo],
                "First.\n\n  It's\tme \u{2014} \u{1f600}",
            ),
        ),
        (
            "mail/2026-07/b1".to_string(),
            scripted_mail(
                "sent-mail",
                "b1",
                "2026-07-01T03:30:00+00:00",
                &[&bo, &cy],
                "(no own text)",
            ),
        ),
        (
            "mail/2026-07/b2".to_string(),
            scripted_mail("sent-mail", "b2", "2026-07-02T03:30:00+00:00", &[], "Note."),
        ),
    ];
    for (id, body) in &files {
        place.put(id, body);
        list.entry(id.clone()).or_default().insert(sha(body));
    }
    let to = [("Rowan", "bo@example.org"), ("C. Dunn", "cy@example.org")];
    let read = vec![
        vec![mail("a1", 6, 3, &to, "Another reading.")],
        vec![mail("b1", 7, 1, &to, "Read."), mail("b2", 7, 2, &to, "")],
    ];
    (place, list, read)
}

#[test]
fn ids_are_the_ones_of_the_first_import() {
    assert_eq!(slug("Zo\u{eb} O'Neil-Ma\u{df} "), "zoe-o-neil-ma");
    assert_eq!(slug("\u{5f20}"), "x");
    assert_eq!(slug("--"), "x");
    let long = slug(&"ab ".repeat(40));
    assert_eq!(long.len(), 59);
    assert!(!long.ends_with('-'));
    let place = Place::new();
    place.run(&months());
    // The start of the SHA-256 of the address, as `shasum -a 256` gives it.
    let cy = format!("people/cy-example-org-{}", &sha("cy@example.org")[..8]);
    assert!(place.path(&cy).is_file());
    assert!(place.path("mail/2026-06/a1").is_file());
    assert_eq!(&sha("abc")[..8], "ba7816bf");
}

#[test]
fn people_carry_names_aliases_and_counts() {
    let place = Place::new();
    let counts = place.run(&months());
    assert_eq!(counts.mails, tally(6, 0, 0));
    assert_eq!(counts.people, tally(2, 0, 0));
    assert_eq!(counts.relations, 6);
    let bo = place.person(BO);
    let c = place.concept(&bo);
    assert_eq!(c.get("title"), Some(&text("Bo Marsh")));
    assert_eq!(
        strings(&c, "aliases"),
        BTreeSet::from(["Rowan Marsh".into()])
    );
    assert_eq!(
        strings(&c, "addresses"),
        BTreeSet::from(["bo@example.org".into()])
    );
    assert_eq!(c.get("source_timestamp"), Some(&text("2026-08-01")));
    assert!(
        place
            .text(&bo)
            .contains("\nMails sent to this address: 4, from 2026-06-02 to 2026-08-01.\n")
    );
    // A person first seen without a name gets one later; the ID stays.
    let cy = place.concept(&place.person("people/cy-example-org-"));
    assert_eq!(cy.get("title"), Some(&text("Cy Dunn")));

    let m = place.concept("mail/2026-06/a1");
    let links = m.get("sent_to").map(link_values).unwrap();
    assert_eq!(links, vec![bo, place.person("people/cy-example-org-")]);
    for (key, want) in [
        ("type", "Message"),
        ("title", "Subject a1"),
        ("source_id", "sent-mail-0a1b2c3d"),
        ("source_kind", "gmail"),
        ("source_item_id", "a1"),
        ("source_timestamp", "2026-06-02T09:30:00Z"),
        ("trust", "untrusted-external"),
    ] {
        assert_eq!(m.get(key), Some(&text(want)), "{key}");
    }
    assert!(
        place
            .text("mail/2026-07/b1")
            .ends_with("---\n\n(no own text)\n")
    );
    assert!(place.concept("mail/2026-08/c2").get("sent_to").is_none());
}

#[test]
fn an_unchanged_second_run_writes_nothing() {
    let place = Place::new();
    place.run(&months());
    let before = place.files();
    let again = place.run(&months());
    assert_eq!(again.mails, tally(0, 0, 6));
    assert_eq!(again.people, tally(0, 0, 2));
    assert_eq!(again.relations, 6);
    assert_eq!(place.files(), before);
}

#[test]
fn a_wider_window_adds_and_a_narrower_one_removes_nothing() {
    let place = Place::new();
    let all = months();
    assert_eq!(place.run(&all[1..]).mails, tally(3, 0, 0));
    let wide = place.run(&all);
    assert_eq!(wide.mails, tally(3, 0, 3));
    assert_eq!(wide.people, tally(0, 2, 0));
    let bo = place.person("people/bo-marsh-");
    assert!(
        place
            .text(&bo)
            .contains("address: 4, from 2026-06-02 to 2026-08-01.")
    );
    let before = place.files();
    assert_eq!(place.run(&all[2..]).mails, tally(0, 0, 2));
    assert_eq!(place.files(), before);
}

#[test]
fn july_entries_are_taken_over_in_place() {
    let (place, list, person) = july();
    let counts = place.try_run(&months(), &list, false).unwrap();
    assert_eq!(counts.mails, tally(5, 0, 1));
    assert_eq!(counts.people, tally(1, 1, 0));
    // One entry per mail and person, under the ID it had.
    assert_eq!(place.person("people/bo-"), person);
    assert!(!place.path("mail/2026-06/a1").exists());
    let c = place.concept(&person);
    assert_eq!(c.get("title"), Some(&text("Bo of the Yard")));
    assert_eq!(c.get("source_id"), Some(&text("sent-mail-2026-07")));
    assert_eq!(c.get("source_timestamp"), Some(&text("2026-08-01")));
    assert_eq!(strings(&c, "aliases").len(), 2);
    for (key, want) in [
        ("sources", "an earlier crawl"),
        ("member_of", "[[organizations/yard]]"),
        ("mentions", "[[events/launch]]"),
    ] {
        assert_eq!(strings(&c, key), BTreeSet::from([want.to_string()]));
    }
    assert_eq!(
        c.body,
        format!("\nMails sent to this address: 4, from 2026-06-02 to 2026-08-01.\n\n{JULY_TEXT}\n")
    );
    // The next run needs no list.
    let before = place.files();
    assert_eq!(place.run(&months()).mails, tally(0, 0, 6));
    assert_eq!(place.files(), before);
}

#[test]
fn a_takeover_changes_no_entry_and_adds_none() {
    let (place, list, read) = both_scripts();
    let before = place.entries();
    let dry = place.try_run(&read, &list, true).unwrap();
    assert_eq!(dry.mails, tally(0, 0, 3));
    assert_eq!(dry.people, tally(0, 0, 2));
    assert_eq!(place.files(), before);
    // The run itself writes its own records and nothing else.
    assert_eq!(place.try_run(&read, &list, false).unwrap(), dry);
    assert_eq!(place.entries(), before);
    assert!(place.files().len() > before.len());
    // A second one, with the list or without it, writes nothing at all.
    let after = place.files();
    assert_eq!(place.run(&read), dry);
    assert_eq!(place.try_run(&read, &list, false).unwrap(), dry);
    assert_eq!(place.files(), after);

    // A new mail changes only the count line, the day and the aliases.
    let bo = place.person("people/bo-of-the-yard-");
    let old = place.concept(&bo);
    let to = [("Rowan", "bo@example.org")];
    let more = [vec![mail("c1", 8, 5, &to, "New.")]];
    let counts = place.run(&more);
    assert_eq!(counts.mails, tally(1, 0, 0));
    assert_eq!(counts.people, tally(0, 1, 0));
    let new = place.concept(&bo);
    for key in ["title", "source_id", "source_item_id", "sources"] {
        assert_eq!(new.get(key), old.get(key), "{key}");
    }
    let head = "\nMails sent to this address: 3, from 2026-06-02 to 2026-08-05.";
    assert_eq!(new.body, format!("{head}\n\n{JULY_TEXT}\n"));
    for id in ["mail/2026-06/a1", "mail/2026-07/b1"] {
        assert_eq!(place.text(id).as_bytes(), before[&format!("kb/{id}.md")]);
    }
}

#[test]
fn an_address_in_another_kind_of_person_entry_gets_no_second_one() {
    let place = Place::new();
    let body = "---\ntype: \"Person\"\ntitle: \"Bo\"\naddresses:\n  - \"Bo@example.org\"\n\
                source_item_id: \"july:people/bo\"\n---\n\nText.\n";
    place.put("people/bo", body);
    let list = Takeover::from([("people/bo".to_string(), BTreeSet::from([sha(body)]))]);
    let counts = place.try_run(&months(), &list, false).unwrap();
    assert_eq!(counts.people, tally(1, 1, 0));
    assert_eq!(place.person("people/bo"), "people/bo");
    let c = place.concept("people/bo");
    assert_eq!(c.get("source_item_id"), Some(&text("july:people/bo")));
    assert!(c.body.ends_with("\n\nText.\n"));
}

#[test]
fn a_role_mailbox_and_an_unknown_name_are_marked() {
    let place = Place::new();
    let (info, person) = ("info@example.com", "person@example.com");
    let to = [
        ("", info),
        ("", person),
        ("Sample Support", "support@example.com"),
    ];
    let mut all = vec![vec![mail("a1", 6, 2, &to, "One.")]];
    assert_eq!(place.run(&all).people, tally(3, 0, 0));
    let kind = |start: &str| {
        let c = place.concept(&place.person(start));
        let of = |key| c.get(key).and_then(Value::as_str).map(String::from);
        (of("type").unwrap(), of("name_status"))
    };
    let unknown = Some("unknown".to_string());
    assert_eq!(kind("people/info-"), ("Mailbox".into(), unknown.clone()));
    assert_eq!(kind("people/person-"), ("Person".into(), unknown));
    assert_eq!(kind("people/sample-support-"), ("Mailbox".into(), None));
    let before = place.files();
    place.run(&all);
    assert_eq!(place.files(), before);

    // A name comes: the mark goes. A personal one makes the mailbox a person.
    let to = [("Sample O'Neil", info), ("Sample Person", person)];
    all.push(vec![mail("b1", 7, 2, &to, "Two.")]);
    assert_eq!(place.run(&all).people, tally(0, 2, 1));
    assert_eq!(kind("people/info-"), ("Person".into(), None));
    assert_eq!(kind("people/person-"), ("Person".into(), None));
    let before = place.files();
    place.run(&all);
    assert_eq!(place.files(), before);
}

/// The whole text of the automatic mail of an unsubscribe click.
const CLICK: &str = "This message was automatically generated by gmail.";

fn left(all: &[(NotAPerson, usize)]) -> BTreeMap<&'static str, usize> {
    all.iter().map(|(why, n)| (why.reason(), *n)).collect()
}

#[test]
fn an_automatic_unsubscribe_mail_makes_no_person() {
    let place = Place::new();
    let ada = ("", "ada@example.com");
    let (bo, cy) = (
        ("Bo Marsh", "bo@example.org"),
        ("Cy Dunn", "cy@example.org"),
    );
    // Cy got a mail of their own before, Bo later, and Ada none.
    let all = [
        vec![
            mail("a1", 6, 1, &[cy], "Hello."),
            mail("a2", 6, 2, &[ada, bo, cy], CLICK),
        ],
        vec![mail("b1", 7, 2, &[bo], "Hello.")],
    ];
    let dry = place.try_run(&all, &BTreeMap::new(), true).unwrap();
    let counts = place.run(&all);
    assert_eq!(counts, dry);
    let one = left(&[(NotAPerson::UnsubscribeMail, 1)]);
    assert_eq!(counts.people.left, one);
    assert_eq!((counts.people.new, counts.relations), (2, 2));
    place.person(BO);
    place.person("people/cy-dunn-");
    // The mail stays, and names nobody.
    let m = place.concept("mail/2026-06/a2");
    assert!(m.get("sent_to").is_none());

    // A repeated import brings nobody back, also when the ledger is lost.
    let before = place.entries();
    place.run(&all);
    assert_eq!(place.entries(), before);
    let ledger = place.tree().join("_sources/sent-mail-0a1b2c3d.jsonl");
    let away = tempfile::tempdir().unwrap();
    std::fs::rename(ledger, away.path().join("lost.jsonl")).unwrap();
    assert_eq!(place.run(&all).people.left, one);
    assert_eq!(place.entries(), before);
}

#[test]
fn a_person_of_an_earlier_run_is_not_counted_as_skipped() {
    let place = Place::new();
    let bo = ("Bo Marsh", "bo@example.org");
    let mut slice = vec![mail("a1", 6, 1, &[bo], "Hello.")];
    let first = place.run(std::slice::from_ref(&slice));
    assert_eq!(first.people, tally(1, 0, 0));
    let entry = place.text(&place.person(BO));
    // The second run lists the first mail again and the click after it.
    slice.push(mail("a2", 6, 2, &[bo], CLICK));
    let counts = place.run(&[slice]);
    assert_eq!(counts.mails, tally(1, 0, 1));
    assert_eq!(counts.people, tally(0, 0, 1));
    assert_eq!(place.text(&place.person(BO)), entry);
}

#[test]
fn a_machine_address_gets_no_person_and_is_counted_by_kind() {
    let place = Place::new();
    let to = [
        ("Sample News", "unsubscribe@example.com"),
        ("", "opt-out@example.com"),
        ("", "bounces+12345@example.com"),
        ("", "bounce-ada=example.org@lists.example.com"),
        ("", "bounce_ab12cd34@example.com"),
        ("", "reply+ab12@example.com"),
        ("", "reply-ab12cd34ef@example.com"),
        ("", "notify@example.com"),
        ("", "notification@example.com"),
        ("", "mailer-daemon@example.com"),
        ("Sample Person", "noreply@example.org"),
        ("", "noreply@example.com"),
        ("Ada", "ada+tag@example.com"),
    ];
    let counts = place.run(&[vec![mail("a1", 6, 2, &to, "Hello.")]]);
    let want = left(&[
        (NotAPerson::Unsubscribe, 2),
        (NotAPerson::Bounce, 3),
        (NotAPerson::ReplyToken, 2),
        (NotAPerson::NoReply, 4),
    ]);
    assert_eq!(counts.people.left, want);
    assert_eq!((counts.people.new, counts.relations), (2, 2));
    let kind = |start: &str| {
        let c = place.concept(&place.person(start));
        c.get("type").and_then(Value::as_str).map(String::from)
    };
    assert_eq!(kind("people/ada-").as_deref(), Some("Person"));
    assert_eq!(kind("people/noreply-").as_deref(), Some("Mailbox"));

    // A personal name in a later mail makes no person of that mailbox.
    let to = [("Sample Person", "noreply@example.com")];
    let counts = place.run(&[vec![mail("b1", 7, 2, &to, "Hello.")]]);
    assert_eq!(counts.people.left, left(&[(NotAPerson::NoReply, 1)]));
    assert_eq!(kind("people/noreply-").as_deref(), Some("Mailbox"));
}

#[test]
fn an_entry_of_a_skipped_address_stays_as_it_is() {
    let place = Place::new();
    let mut list = Takeover::new();
    let mut before = Vec::new();
    let held = ["ada@example.com", "unsubscribe@example.com"];
    for a in held {
        let id = format!("people/old-{}", &sha(a)[..8]);
        let line = "Mails sent to this address: 1, from 2026-06-02 to 2026-06-02.";
        let entry = scripted_person("sent-mail", a, a, "2026-06-02", line);
        place.put(&id, &entry);
        list.insert(id.clone(), BTreeSet::from([sha(&entry)]));
        before.push((id, entry));
    }
    let to = held.map(|a| ("Sample Name", a));
    let all = [vec![mail("a1", 8, 2, &to, CLICK)]];
    let counts = place.try_run(&all, &list, false).unwrap();
    let two = left(&[(NotAPerson::UnsubscribeMail, 2)]);
    assert_eq!(counts.people.left, two);
    assert_eq!((counts.people.new, counts.people.changed), (0, 0));
    for (id, entry) in &before {
        assert_eq!(&place.text(id), entry);
    }
}

/// The trees as they are before the repair: an entry whose address has a
/// quote in front, alone or beside the one with the address itself.
#[test]
fn an_entry_with_a_quoted_address_gets_no_second_one() {
    let (bare, quoted) = ("person@example.com", "'person@example.com");
    let id = |a: &str| format!("people/person-example-com-{}", &sha(a)[..8]);
    let entry = |a: &str| {
        let line = "Mails sent to this address: 1, from 2026-06-02 to 2026-06-02.";
        scripted_person("sent-mail-2026-07", a, a, "2026-06-02", line)
    };
    for (held, want) in [(vec![quoted], quoted), (vec![quoted, bare], bare)] {
        let place = Place::new();
        let mut list = Takeover::new();
        for a in &held {
            place.put(&id(a), &entry(a));
            list.insert(id(a), BTreeSet::from([sha(&entry(a))]));
        }
        let before = place.entries();
        place.try_run(&[], &list, false).unwrap();
        assert_eq!(place.entries(), before, "valid as they are");
        let to = [("Sample Person", bare)];
        let all = [vec![mail("a1", 8, 2, &to, "One.")]];
        let counts = place.run(&all);
        assert_eq!(counts.people, tally(0, 1, 0));
        let c = place.concept(&id(want));
        assert_eq!(c.get("title"), Some(&text("Sample Person")));
        assert_eq!(strings(&c, "addresses"), BTreeSet::from([want.to_string()]));
        let people = place.entries().into_keys();
        assert_eq!(
            people.filter(|p| p.contains("/people/")).count(),
            held.len()
        );
        let before = place.files();
        place.run(&all);
        assert_eq!(place.files(), before);
    }
}

#[test]
fn an_edit_during_the_run_is_left_alone() {
    let place = Place::new();
    // On disk and proven, but not on record: the run stopped before that.
    let at = Rc::new(Cell::new(0));
    let seen = at.clone();
    fail::set(move |name| {
        seen.set(seen.get() + usize::from(name == "sent-mail-ledger"));
        seen.get() > 0
    });
    let stopped = place.try_run(&months()[..1], &Takeover::new(), false);
    fail::clear();
    assert!(stopped.is_err());

    let mut run = place.open(&Takeover::new(), false);
    let slice = months().remove(0);
    for m in &slice {
        assert!(run.wants(&m.id).unwrap());
    }
    let edited = "---\ntype: Message\n---\nMine.\n";
    place.put("mail/2026-06/a1", edited);
    run.apply(&slice).unwrap();
    let counts = run.finish().unwrap();
    assert_eq!(counts.mails.left, BTreeMap::from([(BY_HAND, 1)]));
    assert_eq!((counts.mails.new, counts.mails.unchanged), (0, 2));
    assert_eq!(place.text("mail/2026-06/a1"), edited);

    // The same for a file that appears where a new mail would go.
    let mut run = place.open(&Takeover::new(), false);
    let slice = months().remove(1);
    assert!(run.wants("b1").unwrap());
    place.put("mail/2026-07/b1", edited);
    run.apply(&slice).unwrap();
    let counts = run.finish().unwrap();
    assert_eq!(counts.mails.left, BTreeMap::from([(NOT_PROVEN, 1)]));
    assert_eq!(place.text("mail/2026-07/b1"), edited);
}

#[test]
fn an_entry_changed_or_removed_by_hand_is_left_alone() {
    // An earlier entry with another hash than the list says.
    let (place, list, person) = july();
    let edited = format!("{}\nMy own note.\n", place.text(&person));
    place.put(&person, &edited);
    let counts = place.try_run(&months(), &list, false).unwrap();
    assert_eq!(counts.people.left, BTreeMap::from([(BY_HAND, 1)]));
    assert_eq!(place.text(&person), edited);

    // The same without a list: nothing says who wrote it.
    let (place, _, person) = july();
    let before = (place.text(&person), place.text("mail/2026-05/a1"));
    let counts = place.run(&months());
    assert_eq!(counts.mails.left, BTreeMap::from([(NOT_PROVEN, 1)]));
    assert_eq!(counts.people.left, BTreeMap::from([(NOT_PROVEN, 1)]));
    assert_eq!((place.text(&person), place.text("mail/2026-05/a1")), before);

    // Entries this import wrote, then changed or removed.
    let place = Place::new();
    let mut all = months();
    place.run(&all);
    let bo = place.person(BO);
    let cy = place.person("people/cy-example-org-");
    let edited = format!("{}\nMy own note.\n", place.text(&bo));
    place.put(&bo, &edited);
    place.put("mail/2026-06/a1", "---\ntype: Message\n---\nMine.\n");
    std::fs::rename(place.path(&cy), place.home.join("gone-1")).unwrap();
    std::fs::rename(place.path("mail/2026-06/a2"), place.home.join("gone-2")).unwrap();
    let to = [("Bo", "bo@example.org"), ("Cy", "cy@example.org")];
    all.push(vec![mail("d1", 9, 1, &to, "New.")]);
    let counts = place.run(&all);
    let one_each = BTreeMap::from([(BY_HAND, 1), (REMOVED, 1)]);
    assert_eq!(counts.mails.left, one_each);
    assert_eq!(counts.people.left, one_each);
    assert_eq!(place.text(&bo), edited);
    assert!(!place.path(&cy).exists());
    assert!(!place.path("mail/2026-06/a2").exists());
    assert_eq!(
        place.text("mail/2026-06/a1"),
        "---\ntype: Message\n---\nMine.\n"
    );
}

#[test]
fn a_dry_run_counts_the_same_and_writes_nothing() {
    for with_list in [true, false] {
        let (dry, list, _) = july();
        let (real, _, _) = july();
        let list = if with_list { list } else { BTreeMap::new() };
        let before = dry.files();
        let counts = dry.try_run(&months(), &list, true).unwrap();
        assert_eq!(dry.files(), before);
        assert_eq!(counts, real.try_run(&months(), &list, false).unwrap());
    }
    // Without a tree there is still none afterwards.
    let place = Place::new();
    let counts = place.try_run(&months(), &BTreeMap::new(), true).unwrap();
    assert_eq!(counts.mails.new, 6);
    assert!(!place.tree().exists());
}

#[test]
fn a_run_stopped_at_any_step_goes_on_to_the_same_tree() {
    let (clean, list, _) = july();
    let seen = Rc::new(RefCell::new(0));
    let s = seen.clone();
    fail::set(move |_| {
        *s.borrow_mut() += 1;
        false
    });
    let done = clean.try_run(&months(), &list, false);
    fail::clear();
    done.unwrap();
    let steps = *seen.borrow();
    assert!(steps > 15, "{steps} steps");
    let want = clean.entries();
    for stop in 1..=steps {
        let (place, list, _) = july();
        let at = Cell::new(0);
        // A dead process does nothing more, so every later step fails too.
        fail::set(move |_| {
            at.set(at.get() + 1);
            at.get() >= stop
        });
        let got = place.try_run(&months(), &list, false);
        fail::clear();
        assert!(got.is_err(), "step {stop} did not stop the run");
        // Once a file changed, its record is there: no list is needed.
        place.try_run(&months(), &BTreeMap::new(), false).unwrap();
        assert_eq!(place.entries(), want, "stopped at step {stop}");
        let before = place.files();
        place.run(&months());
        assert_eq!(place.files(), before, "third run after step {stop}");
    }
}

/// `text` as an entry somebody hid, by a change outside any import.
fn hidden(text: &str) -> String {
    let marks = "---\nsource_status: deleted\ntombstoned: '2026-11-01T00:00:00Z'\n";
    text.replacen("---\n", marks, 1)
}

/// The mails of [`half_hidden`]: `a1` to Bo and Cy, `a2` to Cy.
fn june() -> Vec<Vec<SentMail>> {
    let (bo, cy) = (
        ("Bo Marsh", "bo@example.org"),
        ("Cy Dunn", "cy@example.org"),
    );
    vec![vec![
        mail("a1", 6, 1, &[bo, cy], "One."),
        mail("a2", 6, 2, &[cy], "Two."),
    ]]
}

/// A tree of the mails of [`june`] in which the mail `a1` is hidden, and so
/// is Bo, whom only that mail names. The count of Cy is of `a2` only; the
/// list names Cy's file as it is now. A note is deleted at another source.
fn half_hidden() -> (Place, Takeover, [String; 2]) {
    let place = Place::new();
    place.run(&june());
    let (bo, cy) = (place.person(BO), place.person("people/cy-dunn-"));
    place.put("mail/2026-06/a1", &hidden(&place.text("mail/2026-06/a1")));
    let own = format!("{}\n{JULY_TEXT}\n", place.text(&bo));
    place.put(&bo, &hidden(&own));
    let old = place.text(&cy);
    let new = old.replacen("2, from 2026-06-01 to", "1, from 2026-06-02 to", 1);
    assert_ne!(new, old);
    place.put(&cy, &new);
    let note = "---\ntype: Note\nsource_id: n\nsource_status: deleted\n---\nNote.\n";
    place.put("notes/gone", note);
    let list = Takeover::from([(cy.clone(), BTreeSet::from([sha(&new)]))]);
    (place, list, [bo, cy])
}

/// The import forgets which mails it has; every file of a reader stays.
fn lose_the_ledger(place: &Place) {
    let ledger = place.tree().join("_sources/sent-mail-0a1b2c3d.jsonl");
    let away = tempfile::tempdir().unwrap();
    std::fs::rename(ledger, away.path().join("lost.jsonl")).unwrap();
}

fn people_files(place: &Place) -> usize {
    let files = place.entries().into_keys();
    files.filter(|p| p.starts_with("kb/people/")).count()
}

fn links_of(place: &Place, mail: &str) -> Vec<String> {
    let links = place.concept(mail).get("sent_to").map(link_values);
    links.unwrap_or_default()
}

#[test]
fn a_hidden_mail_stays_hidden_and_names_nobody() {
    for with_ledger in [true, false] {
        let (place, list, _) = half_hidden();
        if !with_ledger {
            lose_the_ledger(&place);
        }
        let before = place.entries();
        // Its recipients as they read today: one of them has no entry.
        let mut all = june();
        let dee = ("Dee Fox".to_string(), "dee@example.org".to_string());
        all[0][0].to.push(dee);
        let dry = place.try_run(&all, &list, true).unwrap();
        let counts = place.try_run(&all, &list, false).unwrap();
        assert_eq!(counts, dry);
        assert_eq!(
            counts.mails.left,
            BTreeMap::from([("hidden in the tree", 1)])
        );
        assert_eq!((counts.mails.new, counts.mails.unchanged), (0, 1));
        assert_eq!(counts.people, tally(0, 0, 1));
        assert_eq!(counts.relations, 1);
        assert_eq!(place.entries(), before, "ledger: {with_ledger}");
        let before = place.files();
        assert_eq!(place.run(&all), counts);
        assert_eq!(place.files(), before, "ledger: {with_ledger}");
    }
}

#[test]
fn a_hidden_person_comes_back_with_a_new_mail_under_one_id() {
    // The name as it was, and in another form that would give another ID.
    for name in ["Bo Marsh", "Marsh, Rowan", ""] {
        for with_ledger in [true, false] {
            let (place, list, [bo, _]) = half_hidden();
            if !with_ledger {
                lose_the_ledger(&place);
            }
            let mut all = june();
            let to = [(name, "bo@example.org")];
            all.push(vec![mail("b1", 7, 4, &to, "New.")]);
            let dry = place.try_run(&all, &list, true).unwrap();
            let counts = place.try_run(&all, &list, false).unwrap();
            assert_eq!(counts, dry);
            assert_eq!(counts.people, tally(0, 1, 1), "{name:?}");
            assert_eq!(counts.mails.new, 1);
            assert_eq!(place.person("people/bo-"), bo);
            assert_eq!(people_files(&place), 2, "{name:?}");
            let c = place.concept(&bo);
            for key in ["source_status", "tombstoned"] {
                assert!(c.get(key).is_none(), "{key}");
            }
            assert_eq!(c.get("title"), Some(&text("Bo Marsh")));
            assert_eq!(c.get("source_timestamp"), Some(&text("2026-07-04")));
            let head = "\nMails sent to this address: 1, from 2026-07-04 to 2026-07-04.\n";
            assert_eq!(c.body, format!("{head}\n{JULY_TEXT}\n"));
            assert_eq!(links_of(&place, "mail/2026-07/b1"), vec![bo]);
            let old = place.text("mail/2026-06/a1");
            assert!(old.contains("source_status: deleted"));

            let before = place.files();
            place.run(&all);
            assert_eq!(place.files(), before, "{name:?}");
        }
    }
}

#[test]
fn a_person_of_hidden_and_visible_mails_counts_the_visible_ones() {
    for with_ledger in [true, false] {
        let (place, list, [_, cy]) = half_hidden();
        if !with_ledger {
            lose_the_ledger(&place);
        }
        let head = |count: &str| {
            let line = format!("\nMails sent to this address: {count}.\n");
            assert!(place.text(&cy).contains(&line), "{}", place.text(&cy));
        };
        let before = place.text(&cy);
        head("1, from 2026-06-02 to 2026-06-02");
        let mut all = june();
        place.try_run(&all, &list, false).unwrap();
        assert_eq!(place.text(&cy), before);
        let to = [("Cy Dunn", "cy@example.org")];
        all.push(vec![mail("b1", 7, 4, &to, "New.")]);
        place.run(&all);
        head("2, from 2026-06-02 to 2026-07-04");
        let before = place.files();
        place.run(&all);
        assert_eq!(place.files(), before);
    }
}

/// The tree of [`june`] with the mail `id` hidden and nobody counted again;
/// returns the IDs of Bo and Cy.
fn hidden_without_recount(id: &str) -> (Place, [String; 2]) {
    let place = Place::new();
    place.run(&june());
    let people = [place.person(BO), place.person("people/cy-dunn-")];
    let path = format!("mail/2026-06/{id}");
    place.put(&path, &hidden(&place.text(&path)));
    (place, people)
}

#[test]
fn a_count_goes_down_to_the_visible_mails_without_a_new_one() {
    // Bo is named by `a1` only: with it hidden no visible mail names him.
    let none = BTreeMap::from([("no visible mail names them", 1)]);
    for (id, day, left) in [
        ("a1", "2026-06-02", none),
        ("a2", "2026-06-01", BTreeMap::new()),
    ] {
        for with_ledger in [true, false] {
            let (place, [bo, cy]) = hidden_without_recount(id);
            if !with_ledger {
                lose_the_ledger(&place);
            }
            let (old_bo, before) = (place.text(&bo), place.files());
            let dry = place.try_run(&june(), &Takeover::new(), true).unwrap();
            assert_eq!(place.files(), before);
            let counts = place.run(&june());
            assert_eq!(counts, dry);
            assert_eq!((counts.people.new, counts.people.changed), (0, 1));
            assert_eq!(counts.people.left, left, "{id}");
            let c = place.concept(&cy);
            let head = format!("\nMails sent to this address: 1, from {day} to {day}.\n");
            assert_eq!(c.body, head);
            assert_eq!(c.get("source_timestamp"), Some(&text(day)));
            // A visible person is not hidden, whatever happened to the mails.
            assert_eq!(place.text(&bo), old_bo);
            let before = place.files();
            place.run(&june());
            assert_eq!(place.files(), before, "{id}, ledger: {with_ledger}");
        }
    }
}

#[test]
fn a_wrong_count_in_a_file_not_owned_is_left_and_reported() {
    let (place, [_, cy]) = hidden_without_recount("a1");
    let edited = format!("{}\nMy own note.\n", place.text(&cy));
    place.put(&cy, &edited);
    let counts = place.run(&june());
    let left = BTreeMap::from([(BY_HAND, 1), ("no visible mail names them", 1)]);
    assert_eq!(counts.people.left, left);
    assert_eq!(counts.people.changed, 0);
    assert_eq!(place.text(&cy), edited);
    let before = place.files();
    assert_eq!(place.run(&june()), counts);
    assert_eq!(place.files(), before);
}

#[test]
fn a_stop_during_a_recount_leaves_the_old_count_or_the_new_one() {
    let (clean, [_, cy]) = hidden_without_recount("a1");
    let old = clean.text(&cy);
    let seen = Rc::new(Cell::new(0));
    let s = seen.clone();
    fail::set(move |_| {
        s.set(s.get() + 1);
        false
    });
    let done = clean.try_run(&june(), &Takeover::new(), false);
    fail::clear();
    done.unwrap();
    let new = clean.text(&cy);
    assert_ne!(new, old);
    assert!(seen.get() > 0, "the recount passes no step");
    for stop in 1..=seen.get() {
        let (place, _) = hidden_without_recount("a1");
        let at = Cell::new(0);
        // A dead process does nothing more, so every later step fails too.
        fail::set(move |_| {
            at.set(at.get() + 1);
            at.get() >= stop
        });
        let got = place.try_run(&june(), &Takeover::new(), false);
        fail::clear();
        assert!(got.is_err(), "step {stop} did not stop the run");
        let text = place.text(&cy);
        assert!(text == old || text == new, "step {stop}: {text}");
        place.run(&june());
        assert_eq!(place.text(&cy), new, "stopped at step {stop}");
        let before = place.files();
        place.run(&june());
        assert_eq!(place.files(), before, "third run after step {stop}");
    }
}

#[test]
fn a_person_hidden_for_another_reason_stays_hidden() {
    let (place, _, [_, cy]) = half_hidden();
    // A visible mail names Cy, so the hidden one is not why; nothing names
    // Dee.
    place.put(&cy, &hidden(&place.text(&cy)));
    let dee = "people/dee-fox";
    let entry = "---\ntype: Person\ntitle: Dee Fox\naddresses:\n  - dee@example.org\n\
                 source_id: s\n---\n\nText.\n";
    place.put(dee, &hidden(entry));
    let before = (place.text(&cy), place.text(dee));
    let mut all = june();
    let to = [("C. Dunn", "cy@example.org"), ("Dee", "dee@example.org")];
    all.push(vec![mail("b1", 7, 4, &to, "New.")]);
    let counts = place.run(&all);
    let why = "hidden for another reason than a hidden mail";
    assert_eq!(counts.people.left, BTreeMap::from([(why, 2)]));
    assert_eq!((counts.people.new, counts.people.changed), (0, 0));
    assert_eq!((place.text(&cy), place.text(dee)), before);
    assert_eq!(people_files(&place), 3);
    // The mail is there and links to nobody a reader cannot see.
    assert_eq!(counts.mails.new, 1);
    assert!(links_of(&place, "mail/2026-07/b1").is_empty());
    let before = place.files();
    place.run(&all);
    assert_eq!(place.files(), before);
}

/// Why: #14537: a mail keeps the links it was written with. Read again after
/// the ledger is lost, it can name somebody whom no visible mail links to.
#[test]
fn a_person_without_a_visible_mail_gets_no_empty_count() {
    let visible = hidden_without_recount("a1");
    let (place, list, [bo, _]) = half_hidden();
    for (place, list, bo) in [
        (visible.0, Takeover::new(), visible.1[0].clone()),
        (place, list, bo),
    ] {
        lose_the_ledger(&place);
        let old = place.text(&bo);
        let mut all = june();
        let to = ("Bo Marsh".to_string(), "bo@example.org".to_string());
        all[0][1].to.push(to);
        let counts = place.try_run(&all, &list, false).unwrap();
        let left = BTreeMap::from([("no visible mail names them", 1)]);
        assert_eq!(counts.people.left, left);
        assert_eq!(place.text(&bo), old);
        let before = place.files();
        place.run(&all);
        assert_eq!(place.files(), before);
    }
}

#[test]
fn a_mail_that_cannot_be_read_keeps_a_person_hidden() {
    let (place, list, [bo, _]) = half_hidden();
    place.put("mail/2026-06/a3", "---\ntype: Message\ntitle: Ha");
    let old = place.text(&bo);
    let mut all = june();
    let to = [("Bo Marsh", "bo@example.org")];
    all.push(vec![mail("b1", 7, 4, &to, "New.")]);
    let counts = place.try_run(&all, &list, false).unwrap();
    let why = "a mail that cannot be read could name them";
    assert_eq!(counts.people.left, BTreeMap::from([(why, 1)]));
    assert_eq!(place.text(&bo), old);
    assert!(links_of(&place, "mail/2026-07/b1").is_empty());
    let before = place.files();
    place.run(&all);
    assert_eq!(place.files(), before);
}

#[test]
fn of_two_hidden_entries_the_one_that_can_comes_back() {
    let (place, list, [bo, _]) = half_hidden();
    // The same address, first in the order of the IDs, named by no mail.
    let other = "people/aa";
    let entry = "---\ntype: Person\ntitle: Bo\nsource_id: s\n\
                 source_item_id: to:bo@example.org\n---\n\nText.\n";
    place.put(other, &hidden(entry));
    let old = place.text(other);
    let mut all = june();
    let to = [("Bo Marsh", "bo@example.org")];
    all.push(vec![mail("b1", 7, 4, &to, "New.")]);
    let counts = place.try_run(&all, &list, false).unwrap();
    assert_eq!(counts.people, tally(0, 1, 1));
    assert!(!place.text(&bo).contains("source_status"));
    assert_eq!(place.text(other), old);
    assert_eq!(links_of(&place, "mail/2026-07/b1"), vec![bo]);
}

#[test]
fn a_damaged_person_file_is_not_taken_for_a_missing_one() {
    let (place, list, [bo, _]) = half_hidden();
    let half = "---\nsource_status: deleted\ntitle: Bo Ma";
    place.put(&bo, half);
    let mut all = june();
    let to = [("Marsh, Rowan", "bo@example.org")];
    all.push(vec![mail("b1", 7, 4, &to, "New.")]);
    let counts = place.try_run(&all, &list, false).unwrap();
    assert_eq!(counts.people.left, BTreeMap::from([(BY_HAND, 1)]));
    assert_eq!(place.text(&bo), half);
    assert_eq!(people_files(&place), 2);
}

/// Why: #14537: people are written before the mail that names them, each in
/// one step, so a mail never leads to somebody who is hidden.
#[test]
fn a_stop_while_a_person_comes_back_leaves_no_dead_link() {
    let mut all = june();
    let to = [("Marsh, Rowan", "bo@example.org")];
    all.push(vec![mail("b1", 7, 4, &to, "New.")]);
    let (clean, list, [bo, _]) = half_hidden();
    let seen = Rc::new(Cell::new(0));
    let s = seen.clone();
    fail::set(move |_| {
        s.set(s.get() + 1);
        false
    });
    let done = clean.try_run(&all, &list, false);
    fail::clear();
    done.unwrap();
    let shown = clean.text(&bo);
    assert!(!shown.contains("source_status"), "{shown}");
    assert_eq!(links_of(&clean, "mail/2026-07/b1"), vec![bo]);
    // `log.md` names the runs in their order, which a stop changes.
    let entries = |place: &Place| {
        let mut all = place.entries();
        all.retain(|path, _| path != "kb/log.md");
        all
    };
    let want = entries(&clean);
    assert!(seen.get() > 8, "{} steps", seen.get());
    for stop in 1..=seen.get() {
        let (place, list, [bo, _]) = half_hidden();
        let old = place.text(&bo);
        let new = String::from_utf8(want[&format!("kb/{bo}.md")].clone()).unwrap();
        let at = Cell::new(0);
        // A dead process does nothing more, so every later step fails too.
        fail::set(move |_| {
            at.set(at.get() + 1);
            at.get() >= stop
        });
        let got = place.try_run(&all, &list, false);
        fail::clear();
        assert!(got.is_err(), "step {stop} did not stop the run");
        let now = place.text(&bo);
        assert!(now == old || now == new, "step {stop}: {now}");
        if place.path("mail/2026-07/b1").exists() {
            assert_eq!(links_of(&place, "mail/2026-07/b1"), vec![bo]);
            assert_eq!(now, new, "a dead link after step {stop}");
        }
        place.try_run(&all, &list, false).unwrap();
        assert_eq!(entries(&place), want, "stopped at step {stop}");
        let before = place.files();
        place.run(&all);
        assert_eq!(place.files(), before, "third run after step {stop}");
    }
}

#[test]
fn a_link_anywhere_in_the_tree_is_refused_before_any_write() {
    use std::os::unix::fs::symlink;
    let other = Place::new();
    other.run(&months());
    let kept = other.files();
    for link in [
        "kb",
        "kb/mail",
        "kb/mail/2026-06",
        "kb/people",
        "kb/_sources",
    ] {
        for dry in [true, false] {
            let place = Place::new();
            let at = place.home.join(link);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            let target = other.home.join(link);
            symlink(&target, &at).unwrap();
            let got = place.try_run(&months(), &BTreeMap::new(), dry);
            assert!(matches!(got, Err(OkfError::PathEscape(_))), "{link}");
            assert_eq!(place.files().len(), 0, "{link}");
            assert_eq!(other.files(), kept, "{link}");
        }
    }
    // The parent folder itself.
    let place = Place::new();
    let linked = place.home.join("linked");
    symlink(&other.home, &linked).unwrap();
    let got = SentMailImport::open(&linked, "kb", store(), &BTreeMap::new(), false, now());
    assert!(matches!(got.err(), Some(OkfError::PathEscape(_))));
    // A plain tree opens.
    assert!(place.open(&BTreeMap::new(), true).finish().is_ok());
}
