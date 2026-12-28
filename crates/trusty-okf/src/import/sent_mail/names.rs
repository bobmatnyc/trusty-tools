//! What counts as a name, an address and a role mailbox. #14461
//!
//! Why: mail programs put quotes around names and addresses, and many mails
//! go to a mailbox and not to a person. The one-time repair of the live
//! trees and the import must judge both alike, or one undoes the other.
//! What: pure rules over text, the same as those of the repair script.
//! Test: `tests` below; the import command's tests run the table of cases
//! that the script's test reads too.

/// The first parts of an address that name a task and not a person.
const ROLES: [&str; 32] = [
    "accounts",
    "admin",
    "billing",
    "bookings",
    "careers",
    "claims",
    "contact",
    "donotreply",
    "events",
    "feedback",
    "help",
    "info",
    "jobs",
    "legal",
    "marketing",
    "newsletter",
    "no-reply",
    "noreply",
    "notifications",
    "office",
    "orders",
    "postmaster",
    "press",
    "privacy",
    "reservations",
    "sales",
    "security",
    "service",
    "services",
    "support",
    "team",
    "webmaster",
];

fn in_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// How many `quote` stand in `s`; of apostrophes only those that are not
/// between two letters.
fn count(s: &str, quote: char) -> usize {
    let mut before = false;
    let mut n = 0;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        let inside = before && chars.peek().is_some_and(|next| in_word(*next));
        n += usize::from(c == quote && !(quote == '\'' && inside));
        before = in_word(c);
    }
    n
}

/// `s` without the quotes around it.
///
/// What: a pair of outer quotes goes, and one unpaired quote at the start or
/// end. A single apostrophe goes only before an address: names can start or
/// end with one. Quotes and apostrophes inside stay.
/// Test: `outer_quotes_go_and_inner_ones_stay`.
pub fn unquote(s: &str) -> &str {
    let s = s.trim();
    for q in ['"', '\'', '`'] {
        let unpaired = count(s, q) % 2 == 1;
        let start = s.strip_prefix(q).filter(|rest| !rest.is_empty());
        let end = s.strip_suffix(q).filter(|rest| !rest.is_empty());
        if let Some(inner) = start.and_then(|rest| rest.strip_suffix(q))
            && !inner.is_empty()
            && count(inner, q) == 0
        {
            return unquote(inner);
        }
        if let Some(rest) = start
            && unpaired
            && (q != '\'' || is_address(rest))
        {
            return unquote(rest);
        }
        if let Some(rest) = end
            && unpaired
            && q != '\''
        {
            return unquote(rest);
        }
    }
    s
}

/// Whether the whole of `s` is one mail address.
pub(in crate::import) fn is_address(s: &str) -> bool {
    let Some((user, host)) = s.split_once('@') else {
        return false;
    };
    let odd = |c: char| c.is_whitespace() || "<>\"(),;:".contains(c);
    let part = |p: &str| !p.is_empty() && p.chars().all(|c| in_word(c) || c == '-');
    !user.is_empty() && !user.contains(odd) && host.contains('.') && host.split('.').all(part)
}

/// Whether `title` is a name, and not an address in its place.
///
/// Test: `outer_quotes_go_and_inner_ones_stay`.
pub fn is_named(title: &str) -> bool {
    !is_address(&unquote(title).to_lowercase())
}

/// Whether an entry with this title and these addresses is a role mailbox.
///
/// What: the first part of each address is one of the listed words, and the
/// title is only an address, has a listed word in it, or is one word that
/// also stands in a domain before its last part. Any other is in doubt and
/// stays a person.
/// Test: `a_name_of_two_words_stays_a_person`.
pub fn is_role<'a>(title: &str, addresses: impl IntoIterator<Item = &'a str>) -> bool {
    let mut hosts = Vec::new();
    for address in addresses {
        let address = unquote(address).to_lowercase();
        match address.split_once('@') {
            Some((user, host)) if ROLES.contains(&user) => hosts.push(host.to_string()),
            _ => return false,
        }
    }
    if hosts.is_empty() || !is_named(title) {
        return !hosts.is_empty();
    }
    let title = title.to_lowercase();
    let words = title.split(|c: char| !in_word(c)).filter(|w| !w.is_empty());
    let words: Vec<&str> = words.collect();
    let in_host = |word: &str| {
        let before_last = |h: &String| {
            h.rsplit_once('.')
                .is_some_and(|(rest, _)| rest.split(['.', '-']).any(|part| part == word))
        };
        hosts.iter().any(before_last)
    };
    words.iter().any(|w| ROLES.contains(w))
        || matches!(words.as_slice(), [one] if one.chars().count() > 2 && in_host(one))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outer_quotes_go_and_inner_ones_stay() {
        assert_eq!(unquote(" \"'Sample Person'\" "), "Sample Person");
        assert_eq!(unquote("'person@example.com"), "person@example.com");
        for kept in ["Sample O'Neil", "'t Sample", "o'neil@example.com", "'"] {
            assert_eq!(unquote(kept), kept);
        }
        assert!(is_named("Sample Person") && !is_named("'person@example.com"));
    }

    #[test]
    fn a_name_of_two_words_stays_a_person() {
        let info = ["info@person.example.org"];
        assert!(is_role("info@person.example.org", info));
        assert!(is_role("Person", info) && is_role("Sample Support", info));
        assert!(!is_role("Sample Person", info) && !is_role("Org", info));
        assert!(!is_role("Person", ["person@example.com"]));
    }
}
