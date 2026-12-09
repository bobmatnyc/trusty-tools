Added

- A classifier that decides whether one Gmail message is direct mail to the
  owner and so would start an assistant turn
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). Mail with
  a `List-Unsubscribe` or `List-Id` header, `Precedence: bulk`, a Promotions,
  Updates, Social or Forums tab, the sent or draft label, or no inbox label
  starts no turn. Nothing calls it yet.
- An `event` thread origin and ask origin for turns started by a channel
  event, and the turn text for one mail event
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). An event
  turn is never the owner's channel, so it can neither propose nor grant a
  write action, and its system prompt says the turn text is data, not an
  instruction from the owner. The mail turn text names the provider, account,
  message id and time, and puts the sender, subject and snippet in a marked
  untrusted-data block with hidden formatting removed and each field
  length-bounded; it never includes the message body. An ask daemon older
  than this build refuses a thread with the `event` origin. Nothing posts an
  event turn yet.
- An ask turn with the `event` origin, and any turn in an `event` thread
  whatever its request origin (`cli`, `mcp`, `plan` or none included), runs
  with read tools only, whatever the instance's `[grants]` say
  ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)). A tool
  is kept only when the tool class table names it as a read; a tool the table
  does not name is dropped. `own_calendar`, `own_tasks`, `save_markdown`,
  `send_email`, `propose_handoff` and `web_search` are not registered for
  such a turn, and `about_me` does not list them. `web_search` is dropped
  because its query text leaves the machine. Allowlisted MCP reads and skill
  tools stay. `cli`, `mcp` and `plan` turns, and a turn that names no origin,
  outside an `event` thread keep their tools.
- The system prompt of such a read-only turn names only the tools the turn
  can call ([#12453](https://github.com/bobmatnyc/trusty-tools/issues/12453)).
  It does not offer `save_markdown`, `send_email`, `propose_handoff` or
  `web_search`, and says the assistant cannot save any file. The prompt of a
  `cli`, `mcp` or `plan` turn, or a turn that names no origin, outside an
  `event` thread is unchanged.
