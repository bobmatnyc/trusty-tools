Added

- `session.send` steers a running task: text sent to a session while a `task.run` works reaches the PM agent loop at its next turn boundary, as a `user` message on the next LLM request. A run blocked inside one long LLM call or tool call (a delegation included) sees the message only after that call ends. A send with no task running still only records `Event::SessionInput`, and every send still records it. The `session.send` response is unchanged.
