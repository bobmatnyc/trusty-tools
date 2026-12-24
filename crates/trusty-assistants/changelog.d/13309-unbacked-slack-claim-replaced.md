Fixed

- An ask reply that states a Slack result or failure with no successful
  `slack-mcp` call in the turn is now replaced, whole, by the line "No Slack
  tool ran successfully in this turn; nothing in this reply came from Slack."
  Before, the made-up result stayed in the reply and the line followed it. The
  rest of the reply, its closing `thread-name:` line included, is dropped too,
  since the same turn wrote it. A reply with a message count after other Slack
  calls succeeded but no message search did, such as a channel summary, keeps
  its text and still gets the no-message-search line after it. The Slack check
  now also runs when the reply ends in a not-saved line or already holds a
  no-Slack line copied from history, and that line is never added twice. A
  copied no-Slack line is not itself a Slack result, so a reply whose only
  Slack words are such a copy keeps its text. Which other sentences count as
  a Slack result is unchanged, and a turn with a Slack result is
  still left out of the turn log
  ([#13309](https://github.com/bobmatnyc/trusty-tools/issues/13309)).
