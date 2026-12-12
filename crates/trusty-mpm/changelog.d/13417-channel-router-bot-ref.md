Security
- A Slack reply from the channel router uses only the bot token that the host's `channels.slack.connection.bot_ref` names, read through the daemon's credential store ([#13417](https://github.com/bobmatnyc/trusty-tools/issues/13417)). Nothing on this path reads the retired `com.trusty.agents.slack.*` Keychain items, and a test checks the token name and the router sources.
