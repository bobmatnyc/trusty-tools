Changed
- `import::sent_mail` gives a role mailbox (`info@`, `support@`) the type `Mailbox` and an entry without a known name the mark `name_status: unknown`, which goes when a mail names the person. An entry of an earlier import whose address has a quote in front is found by the address without it (#14461).
