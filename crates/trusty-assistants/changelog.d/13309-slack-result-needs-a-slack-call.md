Fixed

- An ask reply that states a Slack result or failure ("Slack search returned 0
  messages ...", a `SLACK_USER_TOKEN` or "not configured" failure) when no
  `slack-mcp` tool call succeeded in the turn now ends with the line "No Slack
  tool ran successfully in this turn; nothing in this reply came from Slack."
  A reply that only mentions Slack, or follows a successful Slack call, is
  unchanged ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
