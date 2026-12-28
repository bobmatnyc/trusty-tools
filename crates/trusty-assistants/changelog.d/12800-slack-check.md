Added
- `ta plan add --check slack` looks every 15 minutes for new top-level messages in every channel the assistant's Slack connection has joined, and starts one tool-free turn only when there are some; `--exclude` leaves channels out. Direct and group messages and thread replies are not read (#12800).
- A Slack check is refused at the save and at every run unless the assistant's `config.toml` has `[slack_check]` with `enabled = true` and lists `slack-mcp`, and no other assistant has that table (#12800).
- A check that could not read every channel says so in its report and in `ta plan list`; it is never shown as nothing new (#12800).
- A check that settled before a stop cut the same pass keeps its line in the runner's report (#12800).
