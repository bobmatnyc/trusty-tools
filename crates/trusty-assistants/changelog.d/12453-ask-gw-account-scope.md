Changed
- `ta ask`: every gworkspace tool runs as the account bound in the assistant's `[gworkspace] account` (`config.toml`). The read tools overwrite any `account` the model passes, `list_accounts` returns only the bound account, and `send_email` drafts and sends from the same binding. With no binding, or a `config.toml` that cannot be read, the call is refused and nothing reaches gworkspace; there is no fallback account (#12453).
- `ta ask`: the own calendar, calendar conflict and own task list tools are now offered on every ask; `workspace_edit` is still not registered (#12453).
