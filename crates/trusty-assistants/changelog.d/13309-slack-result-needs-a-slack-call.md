Fixed

- An ask reply that states a Slack result or failure ("Slack search returned 0
  messages ...", a `SLACK_USER_TOKEN` or "not configured" failure) when no
  `slack-mcp` tool call succeeded in the turn now ends with the line "No Slack
  tool ran successfully in this turn; nothing in this reply came from Slack."
  A reply that only mentions Slack, or follows a successful Slack call, is
  unchanged ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
- A plain ask whose tool call failed, or whose reply got the no-Slack line, is
  no longer written to `ask-turns.jsonl`, so later asks never replay or
  recall its answer and the console plain-ask history no longer shows it. A
  turn that proposed a still-open write action, or directly follows one, is
  logged as before, so the owner's yes still matches the proposal
  ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
