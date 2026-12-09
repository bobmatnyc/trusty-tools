Added
- `[gworkspace] accounts = ["acct-a", "acct-b"]` binds an assistant to several gworkspace accounts beside `account`, which stays the primary for the calendar, task and send tools. The set is `accounts` plus `account`; an empty list, a blank or signed-out entry, or `accounts` without `account` refuses the whole set naming the key. The gworkspace read tools take an optional `account` argument that must be in the set (omitted means the primary); any other value is refused before a call is made. With two or more accounts the schema offers `account` as an enum, and `list_accounts` returns the whole set with the primary marked. A single-`account` config behaves as before (#12453).

Changed
- `send_email` is registered only when the assistant's `[grants]` table holds `send_email = "approve"`; the default is off, and the approval flow is unchanged. Event and unknown-origin turns stay read-only. An instance that relied on `send_email` needs the row (#12453).
