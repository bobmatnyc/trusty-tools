//! Tests of the contact writer. All people, addresses and numbers are
//! invented. #14462

use std::cell::Cell;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};

use super::*;
use crate::build::registry::{ConnectorParams, Locator};
use crate::bundle::ops::fail;
use crate::import::sent_mail::{SentMail, SentMailImport, Takeover};

fn now(hour: u32) -> DateTime<FixedOffset> {
    let at = Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0).unwrap();
    at.fixed_offset()
}

fn spec(id: &str, kind: &str) -> SourceSpec {
    let locator = Locator::Connector {
        kind: kind.into(),
        params: ConnectorParams::new(),
    };
    SourceSpec::new(id, None, locator, "2026-12-01")
}

fn contact(id: &str, name: &str, addresses: &[&str], phones: &[&str]) -> Contact {
    let all = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    Contact {
        id: id.into(),
        name: name.into(),
        addresses: all(addresses),
        phones: all(phones),
        ..Contact::default()
    }
}

fn hashed(slug: &str, of: &str) -> String {
    format!("people/{slug}-{}", &hex(of)[..8])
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

    /// A tree with one mail to each of these people, by name and address.
    fn mailed(to: &[(&str, &str)]) -> Place {
        let place = Place::new();
        place.mail("m1", to);
        place
    }

    fn mail(&self, id: &str, to: &[(&str, &str)]) {
        let store = spec("sent", "gmail");
        let none = Takeover::default();
        let mut run = SentMailImport::open(&self.home, "kb", store, &none, false, now(0)).unwrap();
        let to = to.iter().map(|(n, a)| (n.to_string(), a.to_string()));
        run.apply(&[SentMail {
            id: id.into(),
            at: Utc.with_ymd_and_hms(2026, 6, 2, 9, 30, 0).unwrap(),
            subject: "Subject".into(),
            to: to.collect(),
            text: "Text.".into(),
        }])
        .unwrap();
        run.finish().unwrap();
    }

    fn path(&self, id: &str) -> PathBuf {
        self.home.join("kb").join(format!("{id}.md"))
    }

    fn concept(&self, id: &str) -> Concept {
        parse(
            &ConceptId::parse(id).unwrap(),
            &std::fs::read(self.path(id)).unwrap(),
        )
        .unwrap()
    }

    fn title(&self, id: &str) -> String {
        let c = self.concept(id);
        c.get("title").unwrap().as_str().unwrap().to_string()
    }

    fn open(&self, dry: bool, hour: u32) -> Result<ContactImport, OkfError> {
        let store = spec("apple-contacts", "apple-contacts");
        ContactImport::open(&self.home, "kb", store, dry, now(hour))
    }

    fn dry(&self, contacts: &[Contact]) -> ContactPlan {
        self.open(true, 9).unwrap().plan(contacts).unwrap()
    }

    fn try_run(
        &self,
        contacts: &[Contact],
        hour: u32,
    ) -> Result<(ContactCounts, Option<String>), OkfError> {
        let mut run = self.open(false, hour)?;
        let plan = run.plan(contacts)?;
        let counts = run.apply(plan)?;
        let name = run.run_name().map(String::from);
        run.finish()?;
        Ok((counts, name))
    }

    fn run(&self, contacts: &[Contact], hour: u32) -> ContactCounts {
        self.try_run(contacts, hour).unwrap().0
    }

    fn undo(&self, name: &str, hour: u32) -> Option<Undone> {
        let mut run = self.open(false, hour).unwrap();
        let done = run.undo(name).unwrap();
        run.finish().unwrap();
        done
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        walkdir::WalkDir::new(&self.home)
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.file_type().is_file())
            .map(|e| {
                let rel = e.path().strip_prefix(&self.home).unwrap();
                let bytes = std::fs::read(e.path()).unwrap();
                (rel.to_string_lossy().into_owned(), bytes)
            })
            .collect()
    }

    fn people(&self) -> BTreeMap<String, Vec<u8>> {
        let mut files = self.files();
        files.retain(|path, _| path.starts_with("kb/people/"));
        files
    }
}

fn counts(new: usize, changed: usize, unchanged: usize) -> ContactCounts {
    ContactCounts {
        new,
        changed,
        unchanged,
        ..ContactCounts::default()
    }
}

fn left(why: &'static str, n: usize) -> ContactCounts {
    ContactCounts {
        left: BTreeMap::from([(why, n)]),
        ..ContactCounts::default()
    }
}

/// A tree that knows one address, and the address book that names it.
fn small() -> (Place, Vec<Contact>) {
    let place = Place::mailed(&[("", "one@example.org")]);
    let book = vec![
        contact("c1", "Sample One", &["One@example.org"], &["+1 555 0100"]),
        contact("c2", "Sample Two", &["two@example.org"], &[]),
        contact("c3", "Sample Three", &[], &["555 0103"]),
    ];
    (place, book)
}

#[test]
fn a_dry_run_counts_and_writes_nothing() {
    let (place, book) = small();
    let before = place.files();
    let plan = place.dry(&book);
    let want = ContactCounts {
        named: 1,
        ..counts(2, 1, 0)
    };
    assert_eq!(plan.counts, want);
    assert_eq!(place.files(), before);
    // The run does what the dry run said, and the seal stands for that.
    assert_eq!(place.dry(&book).seal, plan.seal);
    assert_eq!(place.run(&book, 1), want);
    assert_ne!(place.dry(&book).seal, plan.seal);
}

#[test]
fn the_seal_follows_the_list_and_the_tree() {
    let (place, mut book) = small();
    let seal = place.dry(&book).seal;
    book[1].title = "Boat builder".into();
    assert_ne!(place.dry(&book).seal, seal);
    book[1].title = String::new();
    assert_eq!(place.dry(&book).seal, seal);
    place.mail("m2", &[("", "one@example.org")]);
    assert_ne!(place.dry(&book).seal, seal);
}

#[test]
fn the_same_list_again_changes_nothing() {
    let (place, book) = small();
    place.run(&book, 1);
    let before = place.files();
    let (did, name) = place.try_run(&book, 2).unwrap();
    assert_eq!((did, name), (counts(0, 0, 3), None));
    assert_eq!(place.files(), before);
    // One new value: one entry.
    let mut later = book.clone();
    later[1].phones.push("555 0102".into());
    assert_eq!(place.run(&later, 3), counts(0, 1, 2));
}

#[test]
fn the_same_cards_from_another_mac_change_nothing() {
    let place = Place::new();
    // The two share a number, so the numbers alone cannot tell them apart.
    let mut book = vec![
        contact("c1", "Sample One", &["one@example.org"], &["555 0100"]),
        contact("c2", "Sample Two", &[], &["555 0100"]),
    ];
    place.run(&book, 1);
    let before = place.files();
    for c in &mut book {
        c.id = format!("other-{}", c.id);
    }
    assert_eq!(place.run(&book, 2), counts(0, 0, 2));
    assert_eq!(place.files(), before);
}

#[test]
fn only_an_exact_address_or_number_joins_a_person() {
    let place = Place::mailed(&[
        ("Sample One", "one@example.org"),
        ("Sample Two", "two@example.org"),
    ]);
    // The same name says nothing.
    let book = [contact("c1", "Sample One", &["uno@example.org"], &[])];
    assert_eq!(place.dry(&book).counts, counts(1, 0, 0));
    let book = [
        contact(
            "c1",
            "Sample One",
            &[" ONE@Example.org "],
            &["+49 (0) 555-0101"],
        ),
        contact("c2", "Another Name", &["'two@example.org'"], &[]),
    ];
    assert_eq!(place.run(&book, 1), counts(0, 2, 0));
    assert_eq!(place.people().len(), 2);
    // Later the number alone is enough; a part of it is not.
    let by_number = |n: &str| place.dry(&[contact("c9", "Sample One", &[], &[n])]);
    assert_eq!(by_number("0049 5550101").counts.changed, 1);
    assert_eq!(by_number("5550101").counts.new, 1);
    assert_eq!(by_number("0101").counts.left, left(NO_KEY, 1).left);
}

#[test]
fn numbers_are_compared_by_their_digits() {
    for (raw, want) in [
        ("+1 (555) 010-0199", Some("+15550100199")),
        ("001 555 010 0199", Some("+15550100199")),
        ("(+49) (0)30 / 555.01", Some("+493055501")),
        ("\u{202a}+1\u{a0}555\u{2011}0100\u{202c}", Some("+15550100")),
        ("(030) 555 01", Some("03055501")),
        ("555 0100 x2", None),
        ("call me", None),
        ("+", None),
        ("", None),
    ] {
        assert_eq!(phone(raw).as_deref(), want, "{raw}");
    }
}

#[test]
fn one_card_for_two_people_is_left_and_counted() {
    let place = Place::mailed(&[
        ("Sample One", "one@example.org"),
        ("Sample Two", "two@example.org"),
    ]);
    let before = place.people();
    let both = ["one@example.org", "two@example.org"];
    let book = [contact("c1", "Sample One", &both, &[])];
    assert_eq!(place.run(&book, 1), left(TWO_PEOPLE, 1));
    assert_eq!(place.people(), before);
}

#[test]
fn two_cards_for_one_person_are_left_and_counted() {
    let place = Place::mailed(&[("Sample One", "one@example.org")]);
    let before = place.people();
    let one = |id: &str, a: &str| contact(id, "Sample One", &[a], &[]);
    let book = [one("c1", "one@example.org"), one("c2", "one@example.org")];
    assert_eq!(place.run(&book, 1), left(SEVERAL_CARDS, 2));
    // Nor do two new cards with one address make two people.
    let book = [one("c1", "two@example.org"), one("c2", "two@example.org")];
    assert_eq!(place.run(&book, 2), left(SEVERAL_CARDS, 2));
    assert_eq!(place.people(), before);
    // The card a person has stays theirs.
    place.run(&[one("c1", "one@example.org")], 3);
    let book = [one("c1", "one@example.org"), one("c2", "one@example.org")];
    let want = ContactCounts {
        unchanged: 1,
        ..left(SEVERAL_CARDS, 1)
    };
    assert_eq!(place.run(&book, 4), want);
}

#[test]
fn a_number_two_cards_share_keeps_two_people() {
    let place = Place::new();
    let home = &["555 0100"];
    let book = [
        contact("c1", "Sample One", &["one@example.org"], home),
        contact("c2", "Sample Two", &["two@example.org"], home),
    ];
    assert_eq!(place.run(&book, 1), counts(2, 0, 0));
    assert_eq!(place.run(&book, 2), counts(0, 0, 2));
}

#[test]
fn a_name_fills_an_unknown_one_and_replaces_no_other() {
    let place = Place::mailed(&[
        ("", "one@example.org"),
        ("Sample Two", "two@example.org"),
        ("", "three@example.org"),
    ]);
    let id = |of: &str| {
        let hash = hex(of)[..8].to_string();
        let all = place.people();
        let path = all.keys().find(|p| p.contains(&hash)).unwrap();
        path["kb/".len()..path.len() - ".md".len()].to_string()
    };
    let (one, two) = (id("one@example.org"), id("two@example.org"));
    let three = id("three@example.org");
    assert!(place.concept(&one).get("name_status").is_some());
    // The third got its name by hand.
    let text = std::fs::read_to_string(place.path(&three)).unwrap();
    let text = text.replace("title: three@example.org", "title: My Name");
    std::fs::write(place.path(&three), &text).unwrap();
    let book = [
        contact(
            "c1",
            "Card One",
            &["one@example.org", "uno@example.org"],
            &[],
        ),
        contact("c2", "Card Two", &["two@example.org"], &[]),
        contact("c3", "Card Three", &["three@example.org"], &[]),
    ];
    let want = ContactCounts {
        named: 1,
        ..counts(0, 2, 0)
    };
    let did = place.run(&book, 1);
    assert_eq!(did.left, BTreeMap::from([(BY_HAND, 1)]));
    assert_eq!(
        ContactCounts {
            left: BTreeMap::new(),
            ..did
        },
        want
    );
    let c = place.concept(&one);
    assert_eq!(place.title(&one), "Card One");
    assert!(c.get("name_status").is_none());
    assert_eq!(strings(&c, "addresses").len(), 2);
    assert_eq!(place.title(&two), "Sample Two");
    let aliases = strings(&place.concept(&two), "aliases");
    assert!(aliases.contains("Card Two"));
    let now = std::fs::read_to_string(place.path(&three)).unwrap();
    assert_eq!(now, text);
    // A later mail finds the person and keeps the name.
    place.mail("m2", &[("Mail Name", "uno@example.org")]);
    assert_eq!(place.people().len(), 3);
    assert_eq!(place.title(&one), "Card One");
}

#[test]
fn a_card_stands_with_its_source() {
    let place = Place::mailed(&[("Sample One", "one@example.org")]);
    let mut book = vec![
        contact("c1", "Card One", &["one@example.org"], &["555 0100", "odd"]),
        contact("c2", "Sample Two", &["two@example.org", "odd"], &[]),
    ];
    book[0].organization = "Sample Boats".into();
    book[0].title = "Boat builder".into();
    assert_eq!(place.run(&book, 1).values_left, 2);
    let c = place.concept(&hashed("sample-one", "one@example.org"));
    // The entry is still the mail's; the card says what came from where.
    assert_eq!(c.get("source_id"), Some(&text("sent")));
    let card = cards_of(&c).remove(0);
    for (key, want) in [
        ("source_id", "apple-contacts"),
        ("item", "c1"),
        ("name", "Card One"),
        ("organization", "Sample Boats"),
        ("job_title", "Boat builder"),
    ] {
        assert_eq!(card.get(key), Some(&text(want)), "{key}");
    }
    let one = |s: &str| BTreeSet::from([s.to_string()]);
    assert_eq!(strings_of(card.get("addresses")), one("one@example.org"));
    assert_eq!(strings_of(card.get("phones")), one("5550100"));
    assert_eq!(card.len(), 7);
    let c = place.concept(&hashed("sample-two", "two@example.org"));
    for (key, want) in [
        ("type", "Person"),
        ("title", "Sample Two"),
        ("source_id", "apple-contacts"),
        ("source_kind", "apple-contacts"),
        ("source_item_id", "c2"),
        ("trust", "untrusted-external"),
    ] {
        assert_eq!(c.get(key), Some(&text(want)), "{key}");
    }
    // Another source's card beside it stays.
    let store = spec("other-book", "carddav");
    let mut run = ContactImport::open(&place.home, "kb", store, false, now(2)).unwrap();
    let plan = run.plan(&book[1..]).unwrap();
    run.apply(plan).unwrap();
    run.finish().unwrap();
    let c = place.concept(&hashed("sample-two", "two@example.org"));
    assert_eq!(cards_of(&c).len(), 2);
}

#[test]
fn a_contact_that_is_gone_is_counted_and_stays() {
    let (place, book) = small();
    place.run(&book, 1);
    let before = place.files();
    let want = ContactCounts {
        gone: 2,
        ..counts(0, 0, 1)
    };
    assert_eq!(place.run(&book[..1], 2), want);
    assert_eq!(place.files(), before);
}

#[test]
fn cards_that_name_nobody_are_left() {
    let place = Place::new();
    let mut company = contact("c1", "", &["info@example.org"], &[]);
    company.organization = "Sample Boats".into();
    let book = [
        company,
        contact("c2", "two@example.org", &["two@example.org"], &[]),
        contact("c3", "Sample Three", &[], &["110"]),
    ];
    let did = place.run(&book, 1);
    assert_eq!(did.left, BTreeMap::from([(NO_KEY, 1), (NO_NAME, 2)]));
    assert!(place.people().is_empty());
}

#[test]
fn an_edit_after_the_plan_is_left_alone() {
    let (place, book) = small();
    let mut run = place.open(false, 1).unwrap();
    let plan = run.plan(&book).unwrap();
    let old = place.people();
    let path = place.home.join(old.keys().next().unwrap());
    let mut text = std::fs::read_to_string(&path).unwrap();
    text.push_str("My note.\n");
    std::fs::write(&path, &text).unwrap();
    let want = ContactCounts {
        new: 2,
        ..left(BY_HAND, 1)
    };
    assert_eq!(run.apply(plan).unwrap(), want);
    run.finish().unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn a_person_removed_by_hand_does_not_come_back() {
    // Removed after the mails wrote them, and after the contacts did.
    let (place, book) = small();
    let old = place.people();
    // Moved out of the tree: for the import, the entry is gone.
    let gone = |path: PathBuf| std::fs::rename(path, place.home.join("gone.md")).unwrap();
    gone(place.home.join(old.keys().next().unwrap()));
    let want = ContactCounts {
        new: 2,
        ..left(REMOVED, 1)
    };
    assert_eq!(place.run(&book, 1), want);
    gone(place.path(&hashed("sample-two", "two@example.org")));
    let want = ContactCounts {
        unchanged: 1,
        ..left(REMOVED, 2)
    };
    assert_eq!(place.run(&book, 2), want);
    assert_eq!(place.people().len(), 1);
}

#[test]
fn an_undo_brings_every_person_back() {
    let (place, book) = small();
    assert_eq!(place.open(true, 1).unwrap().last_run().unwrap(), None);
    let old = place.people();
    let (_, name) = place.try_run(&book, 1).unwrap();
    let new = place.people();
    let last = place.open(true, 2).unwrap().last_run().unwrap();
    assert_eq!(last, name);
    let name = name.unwrap();
    let want = Undone {
        restored: 1,
        removed: 2,
        ..Undone::default()
    };
    assert_eq!(place.undo(&name, 2), Some(want));
    assert_eq!(place.people(), old);
    // What was undone can be imported again, under the same names.
    place.run(&book, 3);
    assert!(place.people().keys().eq(new.keys()));
    // The list of another reader is not ours to take back.
    assert_eq!(place.undo("documents-0-0", 4), None);
    assert_eq!(place.undo("contacts-0-0", 4), None);
}

#[test]
fn an_undo_leaves_later_edits_alone() {
    let (place, book) = small();
    let (_, name) = place.try_run(&book, 1).unwrap();
    let path = place.path(&hashed("sample-two", "two@example.org"));
    let text = std::fs::read_to_string(&path).unwrap() + "My note.\n";
    std::fs::write(&path, &text).unwrap();
    let done = place.undo(&name.unwrap(), 2).unwrap();
    assert_eq!((done.restored, done.removed, done.left), (1, 1, 1));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

#[test]
fn a_contact_run_stopped_at_any_step_goes_on() {
    let (clean, book) = small();
    clean.run(&book, 1);
    let want = clean.people();
    // Each step twice: gone on with at once, and after an undo.
    let mut turn = 1;
    loop {
        turn += 1;
        let stop = turn / 2;
        let (place, _) = small();
        let old = place.people();
        let at = Cell::new(0);
        // A dead process does nothing more, so every later step fails too.
        fail::set(move |_| {
            at.set(at.get() + 1);
            at.get() >= stop
        });
        let got = place.try_run(&book, 1);
        fail::clear();
        if got.is_ok() {
            break;
        }
        // The name of the run was not told; it is found, and takes all back.
        let last = place.open(false, 2).unwrap().last_run().unwrap();
        if let Some(name) = last.filter(|_| turn % 2 == 1) {
            assert_eq!(place.undo(&name, 2).unwrap().left, 0, "step {stop}");
            assert_eq!(place.people(), old, "undone after step {stop}");
        }
        place.run(&book, 1);
        assert_eq!(place.people(), want, "stopped at step {stop}");
        let before = place.files();
        assert_eq!(place.run(&book, 3), counts(0, 0, 3), "step {stop}");
        assert_eq!(place.files(), before, "after step {stop}");
    }
    assert!(turn > 20, "{turn} turns");
}

#[test]
fn no_count_and_no_seal_holds_a_contact() {
    let (place, book) = small();
    let plan = place.dry(&book);
    let said = format!("{:?} {}", plan.counts, plan.seal);
    for word in ["Sample", "sample", "example.org", "+1555"] {
        assert!(!said.contains(word), "{word}");
    }
}
