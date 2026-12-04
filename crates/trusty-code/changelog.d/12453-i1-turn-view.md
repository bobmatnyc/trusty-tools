Added
- Every `session.events` envelope recorded during a `task.run` now carries an optional `turn` field (`turn_id`, `started_at`), so a client knows when each turn began. Envelopes outside a run omit the key; older clients ignore it and older daemons' envelopes parse with no turn. `tui_client::TurnViewAdapter` maps envelopes to `trusty_code_tui::turn_view` inputs (#12453).
