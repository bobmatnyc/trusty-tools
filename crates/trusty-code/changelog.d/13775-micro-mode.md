Added

- `--mode micro` (and `mode: "micro"` in `task.run`): a solo run with a short prompt and one tool, `SandboxedBashTool`, whose commands can write only in the project and in one temp directory per run. The run ends on the model's final plain reply, after 40 turns unless `--max-turns` says otherwise, or at its deadline. The request is refused before any model call when another mode would run, the sandbox is not available, there is no project, the agent has no `bash` or has permission rules for other tools, or the session has run in another mode. A trusty-mpm-managed session checks every command as it does a delegated agent's. `--legacy-in-process` refuses micro mode. (#13775)
- The `--legacy-in-process` report states the mode it ran in. (#13775)
