Changed

- The owner's yes in the chat of an unlocked app now sends a waiting mail,
  makes the invite copy, moves the calendar event, saves the file or makes
  the Workspace edit, with no Touch ID prompt at the Mac
  ([#13321](https://github.com/bobmatnyc/trusty-tools/issues/13321),
  [#12975](https://github.com/bobmatnyc/trusty-tools/issues/12975)). The yes
  must still be the first and latest owner message after the question, in
  the same thread, for the exact content shown, and it works once. A yes from
  the browser without the owner token, MCP, a plan, an event or a tool result
  still grants nothing. Such a grant seals no proof: its record names origin
  `chat_owner` and the evidence that reached the assistant (the console's
  owner flag), and its audit line says `via="session"`. The mail question now
  names the length of the text beside the recipient and subject. Handoffs and
  `pa-` actions still need `ta approve` with Touch ID.
- Tests pin that a locked app sends no yes.
