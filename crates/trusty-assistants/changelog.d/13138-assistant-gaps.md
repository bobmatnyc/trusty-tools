Changed

- The date and time line an ask gives the model uses the user profile's
  `timezone` (`~/.trusty-agents/user.toml`, e.g. `America/New_York`) instead of
  the daemon host's zone
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). With no
  zone set the line stays host-local; a zone that is not an IANA name is logged
  as a warning and the line falls back to host-local time.
- The `ask: tool call` log line of a gworkspace call ends with
  `account=<name>`, the bound account profile the call ran as after scoping
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). Only the
  profile name is logged; other tool calls are unchanged.
- Each new `stores/ask-turns.jsonl` record carries `origin`, the entry point
  the ask arrived through (`cli`, `mcp`, `plan`, `event`), taken from the
  request's parsed origin and never from the question or other client text; a
  request with no origin is recorded as `unknown`
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). Older
  lines without the field still read. A `ta` build from before this change
  refuses a line that has `origin`, so a downgrade over a newer log fails to
  load it.
- `memory_remember` takes `replaces`, the drawer ids (from `memory_list`) of
  a fact's earlier versions, and removes them once the new fact is stored, so
  correcting a fact stored without a `fact_key` leaves one fact. Because it
  removes drawers, a `replaces` needs the `memory_forget` grant as well as
  `memory_remember`, and is refused before any write without it
  ([#13138](https://github.com/bobmatnyc/trusty-tools/issues/13138)). Every
  write result now carries an `outcome` sentence: added or stored in a slot,
  which drawers were removed, and the expiry set or "No expiry was set". If a
  named drawer cannot be removed, the call is an error saying both are stored.
  An `expires_at` without a `fact_key` is still refused, now with "nothing was
  saved and no expiry was set".
