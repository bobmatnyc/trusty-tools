Fixed

- The history-compaction note names `recall_session` only when the run registers that tool. A run without it, such as `tcode run-task`, no longer tells the model to call a tool it cannot call (#13698).
- A DailyDriver system prompt now states that the harness adds `finish_task` whenever the run registers it, so an agent configured with fewer tools learns why the request lists one more (#13698).
