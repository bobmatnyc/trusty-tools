Fixed

- An ask reply that states a Slack result or failure ("Slack search returned 0
  messages ...", a `SLACK_USER_TOKEN` or "not configured" failure) when no
  `slack-mcp` tool call succeeded in the turn now ends with the line "No Slack
  tool ran successfully in this turn; nothing in this reply came from Slack."
  A Slack tool named only in inline code counts as naming Slack, and a
  message count counts as a Slack result when the owner's question named
  Slack. A message or result count needs a successful `slack_search_messages`
  call: after only other Slack calls succeeded it ends with "No Slack message
  search ran successfully in this turn; no search result in this reply came
  from Slack." A reply that only mentions Slack, or follows a successful
  Slack call that backs it, is unchanged
  ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
- A plain ask whose tool call failed, or whose reply got the no-Slack line, is
  no longer written to `ask-turns.jsonl`, so later asks never replay or
  recall its answer and the console plain-ask history no longer shows it. A
  failed call that a later call of the same tool recovers does not count, nor
  does a failed engine read of a named connector (its reply only says the
  read failed). A turn that proposed a still-open write action, or directly
  follows one, is logged as before, so the owner's yes still matches the
  proposal. A thread turn of either kind keeps its reply in the thread file
  but is no longer replayed into that thread's later turns
  ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
