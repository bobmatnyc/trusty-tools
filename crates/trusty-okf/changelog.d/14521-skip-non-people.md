Fixed
- `import::sent_mail` no longer makes a person of an unsubscribe, bounce, reply-token or no-reply address, or of the recipient of the mail Gmail writes for an unsubscribe click. The addresses are counted by kind in `Tally::left`; the mails stay, and entries already in a tree are not changed. The rule is `import::sent_mail::skip::not_a_person` (#14521).
