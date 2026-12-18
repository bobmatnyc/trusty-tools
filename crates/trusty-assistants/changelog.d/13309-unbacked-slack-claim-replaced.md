Fixed

- An ask reply that states a Slack result or failure with no successful
  `slack-mcp` call in the turn is now replaced, whole, by the line "No Slack
  tool ran successfully in this turn; nothing in this reply came from Slack."
  Before, the made-up result stayed in the reply and the line followed it. A
  search count with only other Slack calls succeeding is replaced the same way
  by the no-message-search line. The rest of the reply, its closing
  `thread-name:` line included, is dropped too, since the same turn wrote it.
  Which sentences count as a Slack result is unchanged, and such a turn is
  still left out of the turn log
  ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
